//! Local feedback and deferral. The wire takes only an id, so check that
//! the same visit and row are still on screen right up to the write.
use super::*;
use crate::api::{client::CallError, inbox::Period};
use armageddon_proto::local_api::{
    ApiErrorCode,
    proposals::{DeferProposal, MAX_FEEDBACK_CHARS, SendFeedback},
};
use gpui::{Focusable as _, WeakEntity};
use gpui_component::{
    WindowExt as _,
    dialog::DialogId,
    input::{InputEvent, InputState},
};

#[derive(Clone, Copy, PartialEq)]
pub(in crate::inbox) struct PreferenceTarget {
    card: gpui::EntityId,
    visit: u64,
    connection: u64,
    pub(super) version: u64,
    revision: u32,
    focus: Option<Period>,
}

pub(super) enum Request {
    Feedback(Option<String>),
    Time(Timestamp),
}

impl Card {
    pub(in crate::inbox) fn preference_target(
        &self,
        card: gpui::EntityId,
        cx: &App,
    ) -> Option<PreferenceTarget> {
        let brief = &self.proposal.brief;
        if self.editing()
            || self.detached()
            || self.outdated
            || self.busy
            || self.size != Size::Full
            || !brief.state.needs_you()
        {
            return None;
        }
        let store = Store::global(cx)?;
        let s = store.read(cx);
        let inbox = s.inbox()?;
        let row = inbox.rows.iter().find(|r| r.id == brief.id)?;
        if !s.has_inbox_snapshot()
            || !s.can(Method::ProposalsFeedback.capability())
            || !row.needs_you
            || matches!(row.state, ProposalState::Unknown { .. })
            || row.state != brief.state
            || revision_of(row) != self.revision()
        {
            return None;
        }
        Some(PreferenceTarget {
            card,
            visit: self.visit,
            connection: s.client().connection()?,
            version: inbox.version(&brief.id),
            revision: self.revision(),
            focus: inbox.period(),
        })
    }

    pub(super) fn current_preference(&self, t: PreferenceTarget, cx: &App) -> bool {
        self.preference_target(t.card, cx) == Some(t)
            && self
                .owner
                .as_ref()
                .and_then(|v| v.upgrade())
                .is_some_and(|v| {
                    Store::global(cx).is_some_and(|s| {
                        s.read(cx)
                            .inbox()
                            .is_some_and(|i| v.read(cx).allows_preference(t.card, i))
                    })
                })
    }

    pub(super) fn send_preference(
        &mut self,
        t: PreferenceTarget,
        request: Request,
        form: Option<WeakEntity<Form>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.current_preference(t, cx) {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let id = self.proposal.brief.id.clone();
        let expected = id.clone();
        let mark = store.read(cx).inbox().map_or(0, |i| i.mark());
        let feedback = matches!(request, Request::Feedback(_));
        self.set_busy(true, cx);
        let issued = PreferenceTarget {
            visit: self.visit,
            ..t
        };
        let call = store.update(cx, |s, _| {
            use futures::FutureExt as _;
            match request {
                Request::Feedback(text) => s
                    .call(&SendFeedback {
                        id,
                        not_like_this: text.is_none(),
                        text,
                    })
                    .map(|r| r.map(|_| None))
                    .boxed_local(),
                Request::Time(at) => s
                    .call(&DeferProposal {
                        id,
                        until: Defer::Time { at: at.into() },
                    })
                    .map(|r| r.map(Some))
                    .boxed_local(),
            }
        });
        cx.spawn_in(w, async move |card, cx| {
            let result = match call.await {
                Ok(Some(row)) if row.id != expected => {
                    Err(CallError::Api(armageddon_proto::local_api::ApiError::new(
                        ApiErrorCode::Internal,
                        "unexpected proposal",
                    )))
                }
                other => other,
            };
            card.update_in(cx, |c, _, cx| {
                c.set_busy(false, cx);
                if let Some(view) = &c.owner {
                    gpui::App::notify(cx, view.entity_id());
                }
                if feedback && result.is_ok() && c.current_preference(issued, cx) {
                    c.feedback_saved = true;
                }
                // A disconnect invalidates the target. Keep the uncertain
                // outcome on this same visit even when the socket is down.
                if form.is_none()
                    && c.visit == issued.visit
                    && let Err(e) = &result
                {
                    c.set_refusal(Some(problem(e, feedback).0), cx);
                }
            })
            .ok();
            if let Some(form) = form {
                form.update_in(cx, |v, w, cx| {
                    v.sending = false;
                    match &result {
                        Ok(_) => v.close(w, cx),
                        Err(e) => {
                            let (words, uncertain) = problem(e, feedback);
                            v.submission_error = Some(words);
                            v.uncertain = uncertain;
                            v.target = issued;
                            v.disable(false, cx);
                            cx.notify();
                        }
                    }
                })
                .ok();
            }
            if let Ok(Some(row)) = result {
                store.update(cx, |s, cx| {
                    if s.client().connection() == Some(t.connection) {
                        s.answer_row(row, mark, cx);
                    }
                });
            }
        })
        .detach();
    }
}

// An undecodable success can also arrive as Internal. There is no feedback
// readback or idempotency key. Never enable resubmission on that dialog.
fn problem(e: &CallError, feedback: bool) -> (String, bool) {
    let uncertain = match e {
        CallError::Disconnected | CallError::Timeout => true,
        CallError::Api(e) => !matches!(
            e.code,
            ApiErrorCode::InvalidParams
                | ApiErrorCode::Forbidden
                | ApiErrorCode::NotFound
                | ApiErrorCode::UnknownMethod
                | ApiErrorCode::Conflict
        ),
        _ => false,
    };
    if uncertain {
        (
            if feedback {
                "Couldn’t confirm whether feedback was saved."
            } else {
                "Couldn’t confirm the new time. Check Deferred."
            }
            .to_owned(),
            true,
        )
    } else {
        (crate::inbox::words::refused(e), false)
    }
}

enum Fields {
    Text(Entity<TextareaState>),
    Time {
        date: Entity<InputState>,
        time: Entity<InputState>,
        zone: Option<TimeZone>,
    },
}

pub(super) struct Form {
    dialog: Option<DialogId>,
    card: WeakEntity<Card>,
    target: PreferenceTarget,
    fields: Fields,
    cancel: FocusHandle,
    sending: bool,
    uncertain: bool,
    held: bool,
    validation: Option<&'static str>,
    submission_error: Option<String>,
}

#[cfg(test)]
struct PickerZone(TimeZone);
#[cfg(test)]
impl gpui::Global for PickerZone {}

#[cfg(test)]
impl Card {
    pub(in crate::inbox) fn set_picker_zone(zone: TimeZone, cx: &mut App) {
        cx.set_global(PickerZone(zone));
    }
}

fn picker_zone(_cx: &App) -> Option<TimeZone> {
    #[cfg(test)]
    if let Some(zone) = _cx.try_global::<PickerZone>() {
        return Some(zone.0.clone());
    }
    TimeZone::try_system().ok()
}

pub(super) fn open(target: PreferenceTarget, pick: bool, w: &mut Window, cx: &mut Context<Card>) {
    if w.has_active_dialog(cx) {
        return;
    }
    let card = cx.weak_entity();
    let (fields, focus) = if pick {
        let zone = picker_zone(cx);
        let tomorrow = zone
            .as_ref()
            .and_then(|tz| {
                Clock::current(cx)
                    .to_zoned_datetime(tz.clone())
                    .date()
                    .tomorrow()
                    .ok()
            })
            .map(|d| d.to_string())
            .unwrap_or_default();
        let date = cx.new(|cx| InputState::new(w, cx).default_value(tomorrow));
        let time = cx.new(|cx| InputState::new(w, cx).default_value("09:00"));
        let focus = date.focus_handle(cx);
        (Fields::Time { date, time, zone }, focus)
    } else {
        let text = cx.new(|cx| TextareaState::new(w, cx).auto_grow(4, 6));
        let focus = text.focus_handle(cx);
        (Fields::Text(text), focus)
    };
    let form = cx.new(|cx: &mut Context<Form>| {
        if let Some(store) = Store::global(cx) {
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
        }
        if let Fields::Time { date, time, .. } = &fields {
            for field in [date, time] {
                cx.subscribe(field, |form, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        form.validation = None;
                    }
                    cx.notify();
                })
                .detach();
            }
        }
        Form {
            dialog: None,
            card,
            target,
            fields,
            cancel: cx.focus_handle().tab_stop(true),
            sending: false,
            uncertain: false,
            held: false,
            validation: None,
            submission_error: None,
        }
    });
    let view = form.clone();
    let id = w.open_dialog(cx, move |d, _, cx| {
        let t = cx.theme();
        d.keyboard(false)
            .centered()
            .w(px(440.))
            .p_0()
            .border_0()
            .rounded(px(14.))
            .bg(t.popover)
            .shadow(crate::dialogs::shadow(t.mode.is_dark()))
            .close_button(false)
            .overlay_closable(false)
            .child(view.clone())
    });
    form.update(cx, |v, _| v.dialog = Some(id));
    focus.focus(w, cx);
}

fn local(date: &str, time: &str, tz: &TimeZone) -> Result<Timestamp, &'static str> {
    let input = format!("{date} {time}");
    let format = "%Y-%m-%d %H:%M";
    let invalid = "Enter a date as YYYY-MM-DD and a time as HH:MM.";
    let dt = jiff::civil::DateTime::strptime(format, &input).map_err(|_| invalid)?;
    if dt.strftime(format).to_string() != input {
        return Err(invalid);
    }
    tz.to_ambiguous_timestamp(dt)
        .unambiguous()
        .map_err(|_| "That local time is skipped or occurs twice. Pick another time.")
}

impl Form {
    fn current(&self, cx: &App) -> bool {
        self.dialog.is_some()
            && self
                .card
                .upgrade()
                .is_some_and(|card| card.read(cx).current_preference(self.target, cx))
    }

    fn disable(&self, disabled: bool, cx: &mut Context<Self>) {
        match &self.fields {
            Fields::Text(input) => input.update(cx, |s, cx| s.set_disabled(disabled, cx)),
            Fields::Time { date, time, .. } => {
                for f in [date, time] {
                    f.update(cx, |s, cx| s.set_disabled(disabled, cx));
                }
            }
        }
    }

    fn close(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.sending
            && let Some(id) = self.dialog.take()
        {
            w.close_dialog_by_id(id, cx);
        }
    }

    fn request(&mut self, cx: &App) -> Result<Request, &'static str> {
        match &mut self.fields {
            Fields::Text(input) => {
                let text = input.read(cx).value();
                if text.trim().is_empty() {
                    return Err("Write some feedback first.");
                }
                if text.chars().count() > MAX_FEEDBACK_CHARS {
                    return Err("Keep feedback to 2,000 characters.");
                }
                Ok(Request::Feedback(Some(text.to_string())))
            }
            Fields::Time { date, time, zone } => {
                let current = picker_zone(cx);
                if *zone != current {
                    *zone = current;
                    return Err("Your time zone changed. Check the time again.");
                }
                let tz = zone
                    .as_ref()
                    .ok_or("Couldn’t determine the local time zone.")?;
                let at = local(&date.read(cx).value(), &time.read(cx).value(), tz)?;
                if at <= Clock::current(cx) {
                    return Err("Pick a time in the future.");
                }
                Ok(Request::Time(at))
            }
        }
    }

    fn submit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.sending || self.uncertain || !self.current(cx) {
            return;
        }
        let req = match self.request(cx) {
            Ok(r) => r,
            Err(e) => {
                self.validation = Some(e);
                cx.notify();
                return;
            }
        };
        self.sending = true;
        self.validation = None;
        self.submission_error = None;
        self.cancel.focus(w, cx);
        self.disable(true, cx);
        let form = cx.weak_entity();
        let target = self.target;
        self.card
            .update(cx, |card, cx| {
                card.send_preference(target, req, Some(form), w, cx)
            })
            .ok();
        cx.notify();
    }
}

impl Render for Form {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let look = ui::FieldLook {
            disabled: self.sending,
            ..Default::default()
        };
        let (heading, submit, fields) = match &self.fields {
            Fields::Text(input) => (
                "Feedback",
                "Save feedback",
                ui::field_box(
                    ui::FieldLook {
                        focused: input.focus_handle(cx).is_focused(w),
                        ..look
                    },
                    cx,
                )
                .h(px(138.))
                .items_start()
                .debug_selector(|| "feedback-text".into())
                .child(
                    div().typed().flex_1().min_w_0().child(
                        Textarea::new(input)
                            .appearance(false)
                            .disabled(self.sending)
                            .px_0()
                            .py_0()
                            .text_size(px(13.))
                            .line_height(px(20.)),
                    ),
                ),
            ),
            Fields::Time { date, time, zone } => {
                let hint = zone
                    .as_ref()
                    .map(|tz| {
                        let name = tz.iana_name().unwrap_or("Local time");
                        local(&date.read(cx).value(), &time.read(cx).value(), tz)
                            .map(|at| {
                                if name == "UTC" {
                                    "UTC".to_string()
                                } else {
                                    format!("{name} · UTC{}", tz.to_offset(at))
                                }
                            })
                            .unwrap_or_else(|_| name.to_string())
                    })
                    .unwrap_or_else(|| "Local time zone unavailable".into());
                let field = |label: &'static str, input: &Entity<InputState>, id: &'static str| {
                    v_flex()
                        .flex_1()
                        .gap(px(6.))
                        .child(text(12., 500, t.muted_foreground, label))
                        .child(
                            ui::text_field(input, false, look, None, None, w, cx)
                                .debug_selector(move || id.into()),
                        )
                };
                (
                    "Pick a time",
                    "Defer",
                    v_flex()
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .gap(px(12.))
                                .child(field("Date (YYYY-MM-DD)", date, "defer-date"))
                                .child(field("Time (24-hour)", time, "defer-time")),
                        )
                        .child(text(13., 400, t.muted_foreground, hint)),
                )
            }
        };
        let current = self.current(cx);
        let error = if self.uncertain || self.sending || current {
            self.validation
                .map(str::to_owned)
                .or_else(|| self.submission_error.clone())
        } else {
            Some("This card changed or is no longer available. Open it again.".to_owned())
        };
        let state = if self.sending {
            ButtonState::Busy
        } else {
            Card::state_of(current && !self.uncertain)
        };
        let cancel = ui::button(
            "preference-cancel",
            "Cancel",
            ButtonKind::Secondary,
            ButtonHeight::Regular,
            Card::state_of(!self.sending),
            cx,
        )
        .debug_selector(|| "preference-cancel".into())
        .track_focus(&self.cancel)
        .on_click(cx.listener(|v, _, w, cx| v.close(w, cx)));
        let submit = ui::button(
            "preference-submit",
            submit,
            ButtonKind::Primary,
            ButtonHeight::Regular,
            state,
            cx,
        )
        .debug_selector(|| "preference-submit".into())
        .on_click(cx.listener(|v, e: &gpui::ClickEvent, w, cx| {
            if e.click_count() <= 1 {
                v.submit(w, cx);
            }
        }));
        crate::keys::tab_order(v_flex().window_text(cx).w_full().p(px(24.)).gap(px(16.)))
            .capture_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, w, cx| {
                v.held = e.is_held || e.prefer_character_input;
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    w.prevent_default();
                    if !v.held {
                        v.close(w, cx);
                    }
                }
            }))
            .capture_key_up(cx.listener(|v, _: &gpui::KeyUpEvent, w, _| {
                if v.held {
                    w.prevent_default();
                }
            }))
            .child(text(15., 600, t.foreground, heading))
            .child(fields)
            .children(
                error
                    .map(|m| ui::field_problem(m, cx).debug_selector(|| "preference-error".into())),
            )
            .child(
                h_flex()
                    .gap(px(8.))
                    .justify_end()
                    .child(cancel)
                    .child(submit),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_time_requires_one_instant() {
        let tz = TimeZone::get("America/Los_Angeles").unwrap();
        for (day, time) in [
            ("2026-03-08", "02:30"),
            ("2026-11-01", "01:30"),
            ("2026-02-29", "12:00"),
            ("2026-03-08", "24:00"),
            ("2026-03-08", "3:01"),
        ] {
            assert!(local(day, time, &tz).is_err());
        }
        assert_eq!(
            local("2026-03-08", "03:30", &tz).unwrap(),
            "2026-03-08T10:30:00Z".parse::<Timestamp>().unwrap()
        );
    }
}
