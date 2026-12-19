//! The first step's controls, with a separate lifetime from registration.
//! Neither Cancel nor a lost reply can run an Add effect.
use super::*;
use crate::api::client::CallError;
use crate::bridges::add::Fields;
use armageddon_proto::{
    LoopbackUrl,
    local_api::{
        ApiErrorCode, Capability, Mode,
        autonomy::{AutonomyRevision, GetAutonomy},
        bridges::{EditConnection, GetBridge, NewCommand, NewEnvVar, NewMode},
        wire::ErrorDetails,
    },
    settings::Secret,
};

const OLD: &str = "Read only. Update the daemon to edit connections.";
const CHANGED: &str = "The connection changed. Close and reopen Edit to review it again.";
const UNKNOWN: &str =
    "Couldn’t confirm the save. Reopen Edit to check the connection before changing it again.";
const REENTER: &str =
    "Enter a new value for each missing or changed secret, or remove the variable.";
const RELOAD_FAILED: &str =
    "Saved. Couldn’t reload this bridge. Reopen Edit to check its connection.";
const FAILED: &str = "Couldn’t read this connection. Close and reopen Edit to try again.";

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Stage {
    Reading,
    Ready,
    Checking,
    Saving,
    Blocked,
    Closed,
}

pub(super) struct Editor {
    original: Bridge,
    socket: u64,
    revision: Option<AutonomyRevision>,
    initial: Option<Fields>,
    // Only public fields, captured after clearing the replacements. Never
    // submit the same refused edit again just because Save is still held.
    refused: Option<Fields>,
    stage: Stage,
    error: Option<&'static str>,
    pending: Option<EditConnection>,
}

fn same(a: &Bridge, b: &Bridge) -> bool {
    a.id == b.id
        && a.registered_at == b.registered_at
        && a.name == b.name
        && a.mode == b.mode
        && a.enabled == b.enabled
        && a.hello == b.hello
        && !matches!(b.status, BridgeStatus::Removing { .. })
}

fn socket(cx: &App) -> Option<u64> {
    let store = Store::global(cx)?;
    let s = store.read(cx);
    if s.has_bridges_snapshot() && s.can(Capability::Decide) && s.can(Capability::Read) {
        s.client().connection()
    } else {
        None
    }
}

impl SettingsWindow {
    pub(in crate::settings_window) fn connection_title(
        &self,
        bridge: &Bridge,
        above: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let bridge = bridge.clone();
        let enabled = socket(cx).is_some_and(|s| Some(s) != self.unsupported_edit)
            && !matches!(bridge.status, BridgeStatus::Removing { .. });
        let state = if enabled {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };
        h_flex()
            .mt(px(above))
            .mb(px(8.))
            .justify_between()
            .child(text(13., 600, cx.theme().foreground, "Connection").line_height(px(20.)))
            .child(
                div().debug_selector(|| "edit-connection".into()).child(
                    ui::button(
                        "edit-connection",
                        "Edit…",
                        ButtonKind::Secondary,
                        ButtonHeight::Small,
                        state,
                        cx,
                    )
                    .when(enabled, |b| {
                        b.on_click(cx.listener(move |this, e: &gpui::ClickEvent, w, cx| {
                            if e.click_count() <= 1 {
                                this.open_edit(&bridge, w, cx);
                            }
                        }))
                    }),
                ),
            )
    }

    fn open_edit(&mut self, bridge: &Bridge, window: &mut Window, cx: &mut Context<Self>) {
        let Some(socket) = socket(cx) else { return };
        if self.unsupported_edit == Some(socket)
            || window.has_active_dialog(cx)
            || self.page != Page::Bridge(bridge.id.clone())
            || !self.bridges.iter().any(|b| same(bridge, b))
        {
            return;
        }
        let settings = cx.weak_entity();
        let view = cx.new(|cx| {
            let mut d = AddDialog::new(Kind::from_mode(&bridge.mode), settings, window, cx);
            d.edit = Some(Editor {
                original: bridge.clone(),
                socket,
                revision: None,
                initial: None,
                refused: None,
                stage: Stage::Reading,
                error: None,
                pending: None,
            });
            d
        });
        self.edit_connection = Some(view.downgrade());
        self.token = None;
        open(view.clone(), window, cx);
        view.update(cx, |d, cx| {
            d.own.focus(window, cx);
            d.review(window, cx);
        });
    }
}

impl Kind {
    fn from_mode(mode: &Mode) -> Self {
        match mode {
            Mode::Builtin { .. } => Kind::Builtin,
            Mode::Command(_) => Kind::Command,
            Mode::Url { .. } => Kind::Url,
        }
    }
}

// Do not let a single-line control silently normalize a stored public field.
// Display controls as escapes and use the original bytes while unchanged.
fn display(s: &str) -> String {
    if s.contains(['\r', '\n', '\t']) {
        s.escape_debug().to_string()
    } else {
        s.to_owned()
    }
}
fn original_or_edit(value: &str, before: &str) -> String {
    if value == display(before) {
        before.to_owned()
    } else {
        value.to_owned()
    }
}

fn fields(b: &Bridge) -> Option<Fields> {
    let mut fields = Fields {
        name: display(&b.name),
        kind: Kind::from_mode(&b.mode),
        ..Default::default()
    };
    match &b.mode {
        Mode::Builtin { builtin } => fields.builtin = Some(*builtin),
        Mode::Url { base_url } => fields.address = base_url.to_string(),
        Mode::Command(c) => {
            fields.program = display(&c.program);
            fields.folder = display(c.cwd.as_deref().unwrap_or_default());
            fields.args = c.args.clone();
            for v in &c.env {
                if v.secret != v.value.is_none() {
                    return None;
                }
                fields.env.push(EnvRow {
                    name: display(&v.name),
                    value: Zeroizing::new(display(v.value.as_deref().unwrap_or_default())),
                    secret: v.secret,
                    kept: v.secret,
                });
            }
        }
    }
    Some(fields)
}

impl Editor {
    fn live(&self, cx: &App) -> bool {
        socket(cx) == Some(self.socket)
            && Store::global(cx)
                .is_some_and(|s| s.read(cx).bridges().iter().any(|b| same(&self.original, b)))
    }
    fn request(&self, fields: &Fields, inputs: &[EnvInputs]) -> Result<EditConnection, Field> {
        if fields.name.trim().is_empty() {
            return Err(Field::Name);
        }
        let mode = match &self.original.mode {
            Mode::Builtin { builtin } => NewMode::Builtin { builtin: *builtin },
            Mode::Url { .. } => NewMode::Url {
                base_url: LoopbackUrl::try_from(fields.address.as_str())
                    .map_err(|_| Field::Address)?,
            },
            Mode::Command(c) => {
                if fields.program.trim().is_empty() {
                    return Err(Field::Program);
                }
                let mut env = Vec::new();
                let mut names = std::collections::HashSet::new();
                for (ix, row) in fields.env.iter().enumerate() {
                    let source = inputs
                        .get(ix)
                        .and_then(|i| i.original)
                        .and_then(|n| c.env.get(n));
                    let name = source.map_or_else(
                        || row.name.clone(),
                        |v| original_or_edit(&row.name, &v.name),
                    );
                    if name.is_empty() || name.contains(['=', '\0']) || !names.insert(name.clone())
                    {
                        return Err(Field::EnvName(ix));
                    }
                    if row.value.contains('\0') {
                        return Err(Field::EnvValue(ix));
                    }
                    let value = if row.secret && row.value.is_empty() {
                        if inputs.get(ix).and_then(|i| i.kept_name.as_ref()) != Some(&row.name) {
                            return Err(Field::EnvValue(ix));
                        }
                        None
                    } else if row.secret {
                        Some(Secret::new(row.value.as_str()))
                    } else {
                        let before = source.and_then(|v| v.value.as_deref()).unwrap_or_default();
                        Some(Secret::new(original_or_edit(&row.value, before)))
                    };
                    env.push(NewEnvVar {
                        name,
                        value,
                        secret: row.secret,
                    });
                }
                let cwd = if fields.folder.is_empty() && c.cwd.as_deref() != Some("") {
                    None
                } else {
                    Some(original_or_edit(
                        &fields.folder,
                        c.cwd.as_deref().unwrap_or_default(),
                    ))
                };
                NewMode::Command(NewCommand {
                    program: original_or_edit(&fields.program, &c.program),
                    args: fields.args.clone(),
                    env,
                    cwd,
                })
            }
        };
        Ok(EditConnection {
            id: self.original.id.clone(),
            name: original_or_edit(&fields.name, &self.original.name),
            mode,
            revision: self.revision.clone().ok_or(Field::Form)?,
        })
    }
}

impl AddDialog {
    fn wipe_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (input, row) in self.env.iter_mut().zip(&self.add.fields().env) {
            if row.secret {
                if !row.value.is_empty() {
                    input.kept_name = None;
                    input
                        .value
                        .update(cx, |i, cx| i.set_placeholder("", window, cx));
                }
                input.value.clear(window, cx);
            }
        }
        self.read_fields(cx);
    }

    pub(in crate::settings_window) fn leave_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(e) = &mut self.edit else { return };
        if e.stage == Stage::Closed {
            return;
        }
        e.stage = Stage::Closed;
        e.pending = None;
        self.wipe_edit(window, cx);
        window.close_dialog(cx);
        cx.notify();
    }

    pub(super) fn close_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .edit
            .as_ref()
            .is_none_or(|e| matches!(e.stage, Stage::Closed | Stage::Saving))
        {
            return;
        }
        self.settings
            .update(cx, |s, _| s.edit_connection = None)
            .ok();
        self.leave_edit(window, cx);
    }

    fn block_edit(&mut self, why: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = &mut self.edit else { return };
        if e.stage == Stage::Closed {
            return;
        }
        if why == OLD {
            let socket = e.socket;
            self.settings
                .update(cx, |s, cx| {
                    s.unsupported_edit = Some(socket);
                    cx.notify()
                })
                .ok();
        }
        e.stage = Stage::Blocked;
        e.error = Some(why);
        e.pending = None;
        self.wipe_edit(window, cx);
        self.buttons[0].focus(window, cx);
        cx.notify();
    }

    pub(super) fn check_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = &self.edit else { return };
        match e.stage {
            Stage::Closed | Stage::Blocked => {}
            // An edit can itself change the registration before its reply arrives.
            Stage::Saving => {
                if socket(cx) != Some(e.socket) {
                    self.block_edit(UNKNOWN, window, cx)
                }
            }
            _ => {
                if !e.live(cx) {
                    self.block_edit(CHANGED, window, cx)
                }
            }
        }
    }

    pub(super) fn save_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.check_edit(window, cx);
        if !self.edit.as_ref().is_some_and(|e| e.stage == Stage::Ready) {
            return;
        }
        self.commit_arg(window, cx);
        self.read_fields(cx);
        let Some(e) = &mut self.edit else { return };
        let f = self.add.fields();
        if e.initial.as_ref() == Some(f) || e.refused.as_ref() == Some(f) {
            return;
        }
        match e.request(f, &self.env) {
            Ok(call) => {
                e.pending = Some(call);
                e.error = None;
                e.stage = Stage::Checking;
                self.own.focus(window, cx);
                self.wipe_edit(window, cx);
                self.review(window, cx);
            }
            Err(field) => {
                e.error = Some(if matches!(field, Field::EnvValue(_)) {
                    REENTER
                } else {
                    field.problem()
                });
                self.add.problems = vec![field];
                if let Some(input) = self.input_of(field) {
                    input.focus_handle(cx).focus(window, cx)
                }
            }
        }
        cx.notify();
    }

    // A weak view and the stage guard every continuation. A closing dialog drops
    // its queued edit even when the fake or daemon holds the read indefinitely.
    fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = &self.edit else { return };
        let stage = e.stage;
        let id = e.original.id.clone();
        let Some(store) = Store::global(cx) else {
            return;
        };
        let first = store.update(cx, |s, _| s.call(&GetAutonomy {}));
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let first = first.await.map_err(|_| FAILED)?.revision.ok_or(OLD)?;
                let bridge = this
                    .update_in(cx, |d, _, cx| {
                        d.edit
                            .as_ref()
                            .filter(|e| e.stage == stage && e.live(cx))
                            .map(|_| store.update(cx, |s, _| s.call(&GetBridge { id })))
                    })
                    .ok()
                    .flatten()
                    .ok_or(CHANGED)?
                    .await
                    .map_err(|_| FAILED)?;
                let last = this
                    .update_in(cx, |d, _, cx| {
                        d.edit
                            .as_ref()
                            .filter(|e| {
                                e.stage == stage && e.live(cx) && same(&e.original, &bridge)
                            })
                            .map(|_| store.update(cx, |s, _| s.call(&GetAutonomy {})))
                    })
                    .ok()
                    .flatten()
                    .ok_or(CHANGED)?
                    .await
                    .map_err(|_| FAILED)?;
                if last.revision.as_ref() != Some(&first) {
                    return Err(CHANGED);
                }
                Ok(first)
            }
            .await;
            this.update_in(cx, |d, w, cx| {
                let Some(e) = &mut d.edit else { return };
                if e.stage != stage {
                    return;
                }
                let revision = match result {
                    Ok(r) if e.live(cx) => r,
                    Ok(_) => return d.block_edit(CHANGED, w, cx),
                    Err(error) => return d.block_edit(error, w, cx),
                };
                if stage == Stage::Reading {
                    let Some(fields) = fields(&e.original) else {
                        return d.block_edit(FAILED, w, cx);
                    };
                    e.revision = Some(revision);
                    e.initial = Some(fields.clone());
                    e.stage = Stage::Ready;
                    d.add = Add::with_fields(fields);
                    d.show_fields(w, cx);
                    for (n, input) in d.env.iter_mut().enumerate() {
                        input.original = Some(n);
                    }
                    d.first_focus(cx).focus(w, cx);
                } else if let Some(call) = e.pending.take() {
                    if call.revision != revision {
                        return d.block_edit(CHANGED, w, cx);
                    }
                    e.stage = Stage::Saving;
                    d.write_edit(call, store, w, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn write_edit(
        &mut self,
        call: EditConnection,
        store: Entity<Store>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = store.update(cx, |s, _| s.call(&call));
        let id = call.id;
        cx.spawn_in(window, async move |this, cx| {
            let result = answer.await;
            this.update_in(cx, |d, w, cx| {
                let Some(e) = &mut d.edit else { return };
                if e.stage != Stage::Saving {
                    return;
                }
                if socket(cx) != Some(e.socket) {
                    return d.block_edit(UNKNOWN, w, cx);
                }
                match result {
                    Ok(_) => {
                        // Only the subscription can update the underlying page.
                        // Verify the reload belongs to this registration, without
                        // replacing a newer push with the contents of a late read.
                        let reload = store.update(cx, |s, _| s.call(&GetBridge { id }));
                        cx.spawn_in(w, async move |this, cx| {
                            let registration = reload.await;
                            this.update_in(cx, |d, w, cx| {
                                let Some(e) = &mut d.edit else { return };
                                if e.stage != Stage::Saving {
                                    return;
                                }
                                if socket(cx) == Some(e.socket)
                                    && registration.is_ok_and(|b| {
                                        b.id == e.original.id
                                            && b.registered_at == e.original.registered_at
                                            && !matches!(b.status, BridgeStatus::Removing { .. })
                                    })
                                {
                                    e.stage = Stage::Ready;
                                    d.close_edit(w, cx);
                                } else {
                                    d.block_edit(RELOAD_FAILED, w, cx);
                                }
                            })
                            .ok();
                        })
                        .detach();
                    }
                    Err(CallError::Api(error)) if error.code == ApiErrorCode::UnknownMethod => {
                        d.block_edit(OLD, w, cx)
                    }
                    Err(CallError::Api(error))
                        if error.code == ApiErrorCode::InvalidParams && e.live(cx) =>
                    {
                        d.refused_edit(&error.details, w, cx);
                    }
                    Err(CallError::Api(error)) if error.code == ApiErrorCode::Conflict => {
                        d.block_edit(CHANGED, w, cx)
                    }
                    Err(CallError::Api(error)) if error.keyring_failure().is_some() => d
                        .block_edit(
                            "Couldn’t access the keyring. Check it and reopen Edit.",
                            w,
                            cx,
                        ),
                    Err(_) => d.block_edit(UNKNOWN, w, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
    fn refused_edit(
        &mut self,
        details: &ErrorDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = details
            .path
            .iter()
            .chain(details.problems.iter().map(|p| &p.path));
        self.add.problems = paths
            .map(|path| Field::of(path))
            .filter(|field| match *field {
                Field::Arg(i) => {
                    self.add.fields().kind == Kind::Command && i < self.add.fields().args.len()
                }
                other => self.input_of(other).is_some(),
            })
            .collect();

        // A name-only edit can discover that a keyring value marked Kept is
        // missing. Invalidate only that row. Replacements were wiped at Save.
        let mut missing = false;
        for &field in &self.add.problems {
            if let Field::EnvValue(i) = field
                && let Some(input) = self.env.get_mut(i)
                && input.kept_name.take().is_some()
            {
                input
                    .value
                    .update(cx, |i, cx| i.set_placeholder("", window, cx));
                missing = true;
            }
        }
        let Some(e) = &mut self.edit else { return };
        e.stage = Stage::Ready;
        e.refused = Some(self.add.fields().clone());
        e.error = Some(if missing {
            REENTER
        } else {
            "Check the fields and re-enter any replacement secrets."
        });
        let focus = self
            .add
            .problems
            .iter()
            .find_map(|&field| self.input_of(field))
            .map(|input| input.focus_handle(cx))
            .unwrap_or_else(|| {
                if self.add.problems.is_empty() {
                    self.first_focus(cx)
                } else {
                    self.add_arg_focus.clone()
                }
            });
        focus.focus(window, cx);
    }

    pub(super) fn edit_view(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (stage, error) = self
            .edit
            .as_ref()
            .map(|e| (e.stage, e.error))
            .unwrap_or((Stage::Closed, None));
        let [cancel, save] = self.buttons.clone();
        let (id, warning, changed) = if let Some(e) = &self.edit {
            let mode = match e.original.mode {
                Mode::Builtin { .. } => "Built-in",
                Mode::Command(_) => "Command",
                Mode::Url { .. } => "URL",
            };
            let warning = match e.original.mode {
                Mode::Builtin { .. } if e.original.enabled => {
                    "Renaming a running built-in bridge restarts it."
                }
                Mode::Builtin { .. } => "Its settings and credentials stay the same.",
                Mode::Url { .. } => {
                    "The address must be on this computer. The access token stays the same."
                }
                Mode::Command(_) if e.original.enabled => {
                    "A running command restarts. The new command receives any secrets you keep."
                }
                Mode::Command(_) => {
                    "When you enable this bridge, the new command receives any secrets you keep."
                }
            };
            let changed = stage == Stage::Ready
                && ((e.initial.as_ref() != Some(self.add.fields())
                    && e.refused.as_ref() != Some(self.add.fields()))
                    || self
                        .arg
                        .as_ref()
                        .is_some_and(|i| !i.read(cx).value().is_empty()));
            (format!("{mode} · {}", e.original.id), warning, changed)
        } else {
            (String::new(), "", false)
        };
        let ready = stage == Stage::Ready;
        let pending = matches!(stage, Stage::Checking | Stage::Saving);
        let state = if pending {
            ButtonState::Busy
        } else if changed {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };
        let mut body = v_flex()
            .id("edit-body")
            .max_h(w.viewport_size().height - px(218.))
            .overflow_y_scroll();
        if ready {
            body = body.child(self.form(w, cx).flex_none());
        } else if stage != Stage::Blocked {
            body = body.child(
                hint(
                    if pending {
                        "Saving connection…"
                    } else {
                        "Checking connection…"
                    },
                    cx,
                )
                .mt(px(16.)),
            );
        }
        let buttons = h_flex()
            .mt(px(20.))
            .gap(px(8.))
            .justify_end()
            .child(footer_button(
                "edit-cancel",
                if stage == Stage::Blocked {
                    "Close"
                } else {
                    "Cancel"
                },
                ButtonKind::Secondary,
                if stage == Stage::Saving {
                    ButtonState::Disabled
                } else {
                    ButtonState::Ready
                },
                &cancel,
                Self::close_edit,
                cx,
            ))
            .when(ready || pending, |s| {
                s.child(footer_button(
                    "edit-save",
                    "Save",
                    ButtonKind::Primary,
                    state,
                    &save,
                    Self::save_edit,
                    cx,
                ))
            });
        v_flex()
            .id("edit-dialog")
            .debug_selector(|| "edit-dialog".into())
            .track_focus(&self.own)
            .on_action(cx.listener(|d, _: &crate::keys::Save, w, cx| {
                cx.stop_propagation();
                d.save_edit(w, cx);
            }))
            .capture_key_down(|event, w, cx| {
                if event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    w.prevent_default();
                }
            })
            .child(
                h_flex()
                    .items_baseline()
                    .gap(px(12.))
                    .child(text(15., 600, cx.theme().foreground, "Edit connection").flex_none())
                    .child(hint(id, cx).truncate().min_w_0()),
            )
            .child(body)
            .when(ready, |s| {
                s.child(
                    hint(warning, cx)
                        .mt(px(12.))
                        .debug_selector(|| "edit-warning".into()),
                )
            })
            .when_some(error, |s, error| {
                s.child(
                    ui::field_problem(error, cx)
                        .mt(px(10.))
                        .debug_selector(|| "edit-error".into()),
                )
            })
            .child(buttons)
    }
}

#[cfg(test)]
mod tests;
