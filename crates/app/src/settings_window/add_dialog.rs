//! Add bridge (frames `bridge-add-1`, `-2`, `-3`, `-3-waiting`, `-3-error`): a dialog over
//! Settings › Bridges that draws [`Add`], the flow, and runs what it asks for through the store.

mod edit;

use super::secret_input::SecretField;
use std::rc::Rc;
use std::time::Duration;

use armageddon_proto::local_api::bridges::{
    BridgeLine, BuiltinBridge, LogLevel, LogLine, RegenerateToken, RevealToken,
};
use armageddon_proto::local_api::wire::KeyringFailure;
use armageddon_proto::local_api::{Bridge, BridgeStatus, Call};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};

use super::{COPIED_SHOWN, Page, SettingsWindow};
use crate::api::store::{self, Store};
use zeroize::Zeroizing;

use crate::bridges::add::{Add, Answer, Called, Effect, EnvRow, Field, Kind, Outcome, Step, Typed};
use crate::bridges::token::Token;
use crate::bridges::words::{self, Glyph, Last};
use crate::clock::Clock;
use crate::dialogs;
use crate::theme::States;
use crate::ui::{
    self, ButtonHeight, ButtonKind, ButtonState, IconSize, StyledExt as _, icon, text,
};

/// The dialog's width (the mock's `.dialog.add`).
pub const WIDTH: f32 = 640.;
/// The form's label column (the mock's `.mform`).
const LABELS: f32 = 104.;

/// An environment row's fields and buttons.
struct EnvInputs {
    kept_name: Option<String>,
    original: Option<usize>,
    name: Entity<InputState>,
    value: SecretField,
    lock: FocusHandle,
    remove: FocusHandle,
}

/// What the last step shows of a failure while it holds: its words and the end of its log.
#[derive(Clone)]
struct Held {
    last: Last,
    lines: Vec<BridgeLine>,
    ended: Option<String>,
}

pub struct AddDialog {
    choosing_kind: bool,
    // In Edit only the first step's fields are shared. No registration effects.
    edit: Option<edit::Editor>,
    add: Add,
    settings: WeakEntity<SettingsWindow>,
    name: Entity<InputState>,
    program: Entity<InputState>,
    folder: Entity<InputState>,
    address: Entity<InputState>,
    /// The field a new argument is typed in, while it is open.
    arg: Option<Entity<InputState>>,
    env: Vec<EnvInputs>,
    /// The dialog's own: held after a step goes forward, so Enter presses that step's main
    /// button and no other, as after a click.
    own: FocusHandle,
    /// The field the person last typed in: Back puts the focus there.
    last_edited: Option<Field>,
    /// The step the focus was last settled for.
    settled: Step,
    mode_focus: FocusHandle,
    add_arg_focus: FocusHandle,
    add_var_focus: FocusHandle,
    /// The footer's buttons: the one before the last, and the last.
    buttons: [FocusHandle; 2],
    token_focus: [FocusHandle; 2],
    /// The URL bridge's token, while step 2 shows it.
    token: Option<Token>,
    token_busy: bool,
    copied: bool,
    held: Option<Held>,
    _copied_ends: Option<Task<()>>,
    _wake: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    /// The flow's own bridge in an `--add` picture, which the fixture behind doesn't have.
    pictured: Option<Bridge>,
}

impl AddDialog {
    pub fn new(
        kind: Kind,
        settings: WeakEntity<SettingsWindow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let name = field("", window, cx);
        let program = field("", window, cx);
        let folder = field("Optional", window, cx);
        let address = field("http://127.0.0.1:47830", window, cx);
        let mut subscriptions = Vec::new();
        for (input, which) in [
            (&name, Field::Name),
            (&program, Field::Program),
            (&folder, Field::Folder),
            (&address, Field::Address),
        ] {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                move |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.read_fields(cx);
                        this.last_edited = Some(which);
                        cx.notify();
                    }
                },
            ));
        }
        if let Some(store) = Store::global(cx) {
            subscriptions.push(cx.observe_in(&store, window, |this, _, window, cx| {
                this.look(window, cx);
            }));
        }
        let focus = |cx: &mut Context<Self>| cx.focus_handle().tab_stop(true);
        Self {
            edit: None,
            choosing_kind: false,
            add: Add::new(kind),
            own: cx.focus_handle(),
            last_edited: None,
            settled: Step::Form,
            settings,
            name,
            program,
            folder,
            address,
            arg: None,
            env: Vec::new(),
            mode_focus: focus(cx),
            add_arg_focus: focus(cx),
            add_var_focus: focus(cx),
            buttons: [focus(cx), focus(cx)],
            token_focus: [focus(cx), focus(cx)],
            token: None,
            token_busy: false,
            copied: false,
            held: None,
            _copied_ends: None,
            _wake: None,
            _subscriptions: subscriptions,
            pictured: None,
        }
    }

    /// The bridges the daemon shows, and whether it hears the app now.
    fn known(&self, cx: &App) -> (Vec<Bridge>, bool) {
        let (mut known, live) = match Store::global(cx) {
            Some(store) => {
                let store = store.read(cx);
                (store.bridges().to_vec(), store.client().live())
            }
            None => (Vec::new(), false),
        };
        known.extend(self.pictured.clone());
        (known, live)
    }

    /// The field that takes the focus as the dialog opens.
    pub fn first_focus(&self, cx: &App) -> FocusHandle {
        if self.choosing_kind {
            return self.mode_focus.clone();
        }
        self.name.focus_handle(cx)
    }

    /// The flow, for tests and the `--add` pictures.
    pub fn flow(&mut self) -> &mut Add {
        &mut self.add
    }

    /// Fills the inputs from the flow's fields (the `--add` pictures set the fields first).
    pub fn show_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let f = self.add.fields().clone();
        for (input, value) in [
            (&self.name, f.name.as_str()),
            (&self.program, f.program.as_str()),
            (&self.folder, f.folder.as_str()),
            (&self.address, f.address.as_str()),
        ] {
            let value = value.to_owned();
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        self.env.clear();
        for row in &f.env {
            self.push_env_inputs(row, window, cx);
        }
        cx.notify();
    }

    /// The form's fields, read from its inputs: what differs is a change.
    fn read_fields(&mut self, cx: &App) {
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        self.add.typed(Typed {
            name: value(&self.name),
            program: value(&self.program),
            folder: value(&self.folder),
            address: value(&self.address),
            env: self
                .env
                .iter()
                .map(|inputs| (value(&inputs.name), Zeroizing::new(inputs.value.exact(cx))))
                .collect(),
        });
    }

    fn push_env_inputs(&mut self, row: &EnvRow, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.env.len();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(row.name.clone()));
        let kept = if row.kept { "Kept" } else { "" };
        let value = SecretField::new(&row.value, kept, row.secret, window, cx);
        for (input, field) in [(&name, Field::EnvName(ix)), (&*value, Field::EnvValue(ix))] {
            self._subscriptions.push(cx.subscribe_in(
                input,
                window,
                move |this, changed, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        // A changed name must not inherit a kept or newly pasted secret.
                        // Look up the control itself, since removing a row shifts indexes.
                        if this.edit.is_some()
                            && let Some(row) = this.env.iter_mut().find(|row| row.name == *changed)
                            && row.value.read(cx).context_menu_capabilities().is_masked()
                        {
                            row.kept_name = None;
                            row.value.clear(window, cx);
                            row.value
                                .update(cx, |i, cx| i.set_placeholder("", window, cx));
                        }
                        this.read_fields(cx);
                        this.last_edited = Some(field);
                        cx.notify();
                    }
                },
            ));
        }
        let focus = |cx: &mut Context<Self>| cx.focus_handle().tab_stop(true);
        self.env.push(EnvInputs {
            original: None,
            kept_name: row.kept.then(|| row.name.clone()),
            name,
            value,
            lock: focus(cx),
            remove: focus(cx),
        });
    }

    fn add_variable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = EnvRow::default();
        self.push_env_inputs(&row, window, cx);
        self.add.push_env(row);
        if let Some(inputs) = self.env.last() {
            inputs.name.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn remove_variable(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.env.len() {
            self.env.remove(ix).value.clear(window, cx);
            self.add.remove_env(ix);
            cx.notify();
        }
    }

    /// The lock: a secret is masked and kept in the keyring; one already kept, opened, is to be
    /// typed again.
    fn toggle_secret(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(value) = self.env.get(ix).map(|inputs| inputs.value.clone()) else {
            return;
        };
        // Never turn a secret into a visible, cacheable environment value.
        if self.add.fields().env[ix].secret {
            value.clear(window, cx);
            self.read_fields(cx);
        }
        let Some(secret) = self.add.toggle_secret(ix) else {
            return;
        };
        if self.edit.is_some() {
            self.env[ix].kept_name = None;
            value.update(cx, |input, cx| input.set_placeholder("", window, cx));
        }
        value.update(cx, |input, cx| input.set_masked(secret, window, cx));
        cx.notify();
    }

    /// The `+` after the arguments: a field for one more.
    fn open_arg(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.arg.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx));
            self._subscriptions.push(cx.subscribe_in(
                &input,
                window,
                |this, input, event: &InputEvent, window, cx| match event {
                    // A space ends a word unless it is inside quotes.
                    InputEvent::Change => {
                        let text = input.read(cx).value().to_string();
                        if text.ends_with(' ') && !opens_quote(&text) {
                            this.commit_arg(window, cx);
                        } else if this.edit.is_some() {
                            cx.notify();
                        }
                    }
                    InputEvent::Blur => this.commit_arg(window, cx),
                    _ => {}
                },
            ));
            self.arg = Some(input);
        }
        if let Some(input) = &self.arg {
            input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// The argument typed becomes a chip, its quotes taken off; an empty one closes the field.
    fn commit_arg(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.arg.clone() else {
            return;
        };
        let text = input.read(cx).value().to_string();
        let word = unquote(text.trim());
        // Edit preserves literal empty arguments, including one explicitly typed as "".
        let explicit_empty = self.edit.is_some() && matches!(text.trim(), "\"\"" | "''");
        if word.is_empty() && !explicit_empty {
            self.arg = None;
        } else {
            self.add.push_arg(word);
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    fn remove_arg(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.add.fields().args.len() {
            self.add.remove_arg(ix);
            cx.notify();
        }
    }

    /// The first page is local. No credentials or process are created until the form is submitted.
    fn choose_kind(&self, cx: &Context<Self>) -> gpui::Div {
        let t = cx.theme();
        let kind = self.add.fields().kind;
        let mut options = v_flex().mt(px(24.)).gap(px(10.)).child(text(
            15.,
            600,
            t.foreground,
            "What kind of bridge is it?",
        ));
        for (k, id, title, detail) in [
            (
                Kind::Url,
                "add-kind-url",
                "A URL the bridge serves",
                "The bridge runs on its own. Armageddon calls its address.",
            ),
            (
                Kind::Command,
                "add-kind-command",
                "A program Armageddon runs",
                "Armageddon starts it and talks to it over standard input and output.",
            ),
        ] {
            let selected = k == kind;
            options = options.child(
                h_flex()
                    .id(id)
                    .debug_selector(move || id.into())
                    .when(selected, |d| d.track_focus(&self.mode_focus).focus_ring(cx))
                    .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, _, cx| {
                        let kind = match e.keystroke.key.as_str() {
                            "up" | "left" => Kind::Url,
                            "down" | "right" => Kind::Command,
                            _ => return,
                        };
                        this.set_kind(kind, cx);
                        cx.stop_propagation();
                    }))
                    .px(px(16.))
                    .py(px(14.))
                    .gap(px(12.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(if selected { t.foreground } else { t.border })
                    .cursor_pointer()
                    .hover(|s| s.bg(t.list_hover))
                    .child(ui::radio_mark(selected, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(text(14., 500, t.foreground, title))
                            .child(text(13., 400, t.muted_foreground, detail)),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.set_kind(k, cx);
                        this.mode_focus.focus(w, cx);
                    })),
            );
        }
        options
    }

    fn return_to_kind(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.add.step == Step::Form && !self.add.busy() && self.add.registered().is_none() {
            self.choosing_kind = true;
            self.mode_focus.focus(window, cx);
            cx.notify();
        }
    }
    fn set_kind(&mut self, kind: Kind, cx: &mut Context<Self>) {
        if self.add.fields().kind != kind {
            self.add.set_kind(kind);
            cx.notify();
        }
    }

    /// Enter: the focused button, as a click on it; an open argument becomes a chip; else the
    /// main button.
    pub fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = &self.arg
            && input.focus_handle(cx).is_focused(window)
        {
            self.commit_arg(window, cx);
            return;
        }
        let [before, last] = self.buttons.clone();
        if before.is_focused(window) {
            self.secondary(window, cx);
        } else if last.is_focused(window) || (self.edit.is_none() && !self.footer_focused(window)) {
            self.main(window, cx);
        }
    }

    fn footer_focused(&self, window: &Window) -> bool {
        self.buttons.iter().any(|b| b.is_focused(window))
    }

    /// The main button: Continue, Done, Open settings or Try again.
    fn main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing_kind {
            self.choosing_kind = false;
            self.name.focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }
        if self.edit.is_some() {
            self.save_edit(window, cx);
            return;
        }
        // Open settings: Done, then the bridge's first empty field that needs a value.
        let open_settings = self
            .needs_settings(cx)
            .then(|| self.add.registered().cloned())
            .flatten();
        if let Some(id) = open_settings {
            self.read_fields(cx);
            let (known, _) = self.known(cx);
            let effect = self.add.next(&known);
            self.run(effect.into_iter().collect(), window, cx);
            self.settings
                .update(cx, |settings, cx| settings.fill_in(&id, window, cx))
                .ok();
            return;
        }
        match (self.add.step, self.outcome(cx)) {
            (Step::Connect, Outcome::Failed) => {
                if store::acting(self.try_again_id(), cx) != ButtonState::Ready {
                    return;
                }
                let effect = self.add.try_again();
                self.held = None;
                self.run(effect.into_iter().collect(), window, cx);
            }
            (Step::Connect, Outcome::Waiting) => {}
            _ => {
                if self.add.step == Step::Form
                    && store::acting("add-continue", cx) != ButtonState::Ready
                {
                    return;
                }
                // An argument still being typed is one: it goes with the others.
                if self.add.step == Step::Form {
                    self.commit_arg(window, cx);
                }
                self.read_fields(cx);
                let (known, _) = self.known(cx);
                let effect = self.add.next(&known);
                self.run(effect.into_iter().collect(), window, cx);
            }
        }
        self.settle_focus(window, cx);
        cx.notify();
    }

    /// The button before the main one: Cancel on the form, else Back (and Cancel while
    /// waiting, the last of the two).
    fn secondary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.add.step {
            Step::Form if !self.choosing_kind && self.add.registered().is_none() => {
                self.return_to_kind(window, cx)
            }
            Step::Form => self.cancel(window, cx),
            _ => self.back(window, cx),
        }
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add.back();
        self.held = None;
        self.left_token();
        self.settle_focus(window, cx);
        cx.notify();
    }

    /// After the step changes, the focus is never left in the footer, whose two buttons are
    /// other buttons now: back on the form it goes to the field last typed in (else Name), and
    /// forward to the dialog itself, so only a Tab puts it on Cancel or Back.
    fn settle_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let step = self.add.step;
        if step == self.settled {
            return;
        }
        self.settled = step;
        if step == Step::Form {
            let field = self
                .last_edited
                .and_then(|field| self.input_of(field))
                .unwrap_or(&self.name);
            field.focus_handle(cx).focus(window, cx);
        } else {
            self.own.focus(window, cx);
        }
    }

    /// The input a field is typed in, when the form shows it now.
    fn input_of(&self, field: Field) -> Option<&Entity<InputState>> {
        let kind = self.add.fields().kind;
        match field {
            Field::Name => Some(&self.name),
            Field::Program if kind == Kind::Command => Some(&self.program),
            Field::Folder if kind == Kind::Command => Some(&self.folder),
            Field::EnvName(ix) if kind == Kind::Command => self.env.get(ix).map(|e| &e.name),
            Field::EnvValue(ix) if kind == Kind::Command => self.env.get(ix).map(|e| &*e.value),
            Field::Address if kind == Kind::Url => Some(&self.address),
            _ => None,
        }
    }

    /// Cancel: the dialog closes at once, and a bridge it registered is removed.
    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit.is_some() {
            self.close_edit(window, cx);
            return;
        }
        let (_, live) = self.known(cx);
        let effects = self.add.cancel(live);
        self.run(effects, window, cx);
    }

    /// Escape: Close. A bridge that has connected is kept; before, as Cancel.
    pub fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit.is_some() {
            self.close_edit(window, cx);
            return;
        }
        let (known, live) = self.known(cx);
        let needs_settings = self.needs_settings(cx);
        let effects = self.add.escape(&known, needs_settings, live);
        self.run(effects, window, cx);
    }

    /// The token goes as soon as its step does.
    fn left_token(&mut self) {
        if self.add.step != Step::Token {
            self.token = None;
            self.copied = false;
        }
    }

    fn outcome(&self, cx: &App) -> Outcome {
        let (known, _) = self.known(cx);
        self.add.outcome(&known)
    }

    /// The last step's bridge connected and says it needs its settings: Open settings is the
    /// main button.
    fn needs_settings(&self, cx: &App) -> bool {
        if self.add.step != Step::Connect || self.outcome(cx) != Outcome::Connected {
            return false;
        }
        let (known, _) = self.known(cx);
        self.add.bridge(&known).is_some_and(|b| {
            matches!(b.status, BridgeStatus::NeedsSettings { .. })
                && super::form_view::FormView::has_settings(b)
        })
    }

    fn try_again_id(&self) -> &'static str {
        match self.add.fields().kind {
            Kind::Builtin | Kind::Command => "add-restart",
            Kind::Url => "add-test",
        }
    }

    /// The store changed: the flow settles a lost register and follows its bridge.
    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit.is_some() {
            self.check_edit(window, cx);
            return;
        }
        let (known, live) = self.known(cx);
        let effect = self.add.look(&known, live, Clock::current(cx));
        if let Some(bridge) = self.add.bridge(&known)
            && self.add.step == Step::Connect
            && crate::bridges::add::outcome_of(bridge) == Outcome::Failed
        {
            let lines = match &bridge.status {
                armageddon_proto::local_api::BridgeStatus::Exited { last_lines, .. } => last_lines
                    .iter()
                    .filter_map(|l| match l {
                        LogLine::Stdout(l) | LogLine::Stderr(l) => Some(l.clone()),
                        LogLine::Daemon(_) => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            self.held = Some(Held {
                last: words::last_step(bridge),
                lines,
                ended: words::ended(&bridge.status),
            });
        }
        if let Some(bridge) = self.add.bridge(&known)
            && crate::bridges::add::outcome_of(bridge) == Outcome::Connected
        {
            self.held = None;
        }
        self.run(effect.into_iter().collect(), window, cx);
        self.settle_focus(window, cx);
        self.wake_when_due(window, cx);
        cx.notify();
    }

    /// A register refused as taken waits for its bridge to show; at the end of the wait the
    /// flow looks once more.
    fn wake_when_due(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(until) = self.add.waiting_until() else {
            self._wake = None;
            return;
        };
        let left = until.duration_since(Clock::current(cx));
        let left = Duration::try_from(left).unwrap_or_default() + Duration::from_secs(1);
        self._wake = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(left).await;
            this.update_in(cx, |this, window, cx| this.look(window, cx))
                .ok();
        }));
    }

    /// Runs what the flow asks for.
    fn run(&mut self, effects: Vec<Effect>, window: &mut Window, cx: &mut Context<Self>) {
        for effect in effects {
            match effect {
                Effect::Register(params) => {
                    self.call(Called::Register, params, |_| Answer::Done, window, cx)
                }
                Effect::Update(params) => {
                    self.call(Called::Update, params, |_| Answer::Done, window, cx)
                }
                Effect::Look(params) => self.call(
                    Called::Look,
                    params,
                    |bridge| Answer::Found(Some(Box::new(bridge))),
                    window,
                    cx,
                ),
                Effect::Restart(params) => {
                    self.call(Called::Restart, params, |_| Answer::Done, window, cx)
                }
                Effect::Test(params) => {
                    self.call(Called::Test, params, |_| Answer::Done, window, cx)
                }
                // The dialog doesn't wait: the call goes on after it closes.
                Effect::Remove(params) => {
                    if let Some(store) = Store::global(cx) {
                        let answer = store.update(cx, |store, _| store.call(&params));
                        cx.spawn(async move |_, _| {
                            if let Err(e) = answer.await {
                                eprintln!(
                                    "armageddon: couldn't remove the half-added bridge {}: {e}",
                                    params.id
                                );
                            }
                        })
                        .detach();
                    }
                }
                Effect::Close(page) => {
                    for (row, inputs) in self.add.fields().env.iter().zip(&self.env) {
                        if row.secret {
                            inputs.value.clear(window, cx);
                        }
                    }
                    self.read_fields(cx);
                    self.token = None;
                    window.close_dialog(cx);
                    if let Some(id) = page {
                        self.settings
                            .update(cx, |settings, cx| {
                                settings.show(Page::Bridge(id), window, cx)
                            })
                            .ok();
                    }
                }
            }
        }
        self.left_token();
    }

    fn call<C: Call + 'static>(
        &mut self,
        called: Called,
        params: C,
        read: fn(C::Result) -> Answer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let answer = store.update(cx, |store, _| store.call(&params));
        cx.spawn_in(window, async move |this, cx| {
            let result = answer.await;
            this.update_in(cx, |this, window, cx| {
                let answer = match result {
                    Ok(result) => read(result),
                    Err(e) => Answer::of(&e),
                };
                let (known, _) = this.known(cx);
                let effect = this
                    .add
                    .answered(called, answer, &known, Clock::current(cx));
                this.show_kept(window, cx);
                this.run(effect.into_iter().collect(), window, cx);
                this.settle_focus(window, cx);
                this.wake_when_due(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A secret the daemon now keeps: its field is emptied, and says so.
    fn show_kept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (row, inputs) in self.add.fields().env.iter().zip(&self.env) {
            if row.kept && row.value.is_empty() && !inputs.value.read(cx).value().is_empty() {
                inputs.value.clear(window, cx);
                inputs.value.update(cx, |input, cx| {
                    input.set_placeholder("Kept", window, cx);
                });
            }
        }
    }

    /// Reveal: the token, asked for now and shown until step 2 is left; again, it hides.
    fn reveal(&mut self, cx: &mut Context<Self>) {
        if self.token.take().is_some() {
            cx.notify();
            return;
        }
        self.fetch_token(false, cx);
    }

    /// Copy: the token to the clipboard, and kept nowhere else.
    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(token) = &self.token {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(token.expose().to_owned()));
            self.show_copied(cx);
            return;
        }
        self.fetch_token(true, cx);
    }

    fn fetch_token(&mut self, copy: bool, cx: &mut Context<Self>) {
        let (Some(store), Some(id)) = (Store::global(cx), self.add.registered().cloned()) else {
            return;
        };
        if self.token_busy {
            return;
        }
        self.token_busy = true;
        let answer = store.update(cx, |store, _| store.call(&RevealToken { id }));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| {
                this.token_busy = false;
                if let Ok(answer) = result {
                    let token = Token::from(answer);
                    if copy {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                            token.expose().to_owned(),
                        ));
                        this.show_copied(cx);
                    } else if this.add.step == Step::Token {
                        this.token = Some(token);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn show_copied(&mut self, cx: &mut Context<Self>) {
        self.copied = true;
        self._copied_ends = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_SHOWN).await;
            this.update(cx, |this, cx| {
                this.copied = false;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Regenerate…: asks first, then a new token; one shown is fetched again.
    fn regenerate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.add.registered().cloned() else {
            return;
        };
        let name = self.add.fields().name.trim().to_owned();
        let this = cx.weak_entity();
        dialogs::confirm(
            dialogs::Confirm {
                title: format!("Regenerate {name}'s token?"),
                body: "The current token stops working at once. Paste the new one into the \
                       bridge's settings."
                    .into(),
                action: "Regenerate",
                state: Rc::new(|cx| store::acting("token-regenerate", cx)),
                on_confirm: Rc::new(move |_, cx| {
                    let Some(store) = Store::global(cx) else {
                        return;
                    };
                    let answer = store.update(cx, |store, _| {
                        store.call(&RegenerateToken { id: id.clone() })
                    });
                    let this = this.clone();
                    cx.spawn(async move |cx| {
                        if answer.await.is_ok() {
                            this.update(cx, |this, cx| {
                                if this.token.take().is_some() {
                                    this.fetch_token(false, cx);
                                }
                            })
                            .ok();
                        }
                    })
                    .detach();
                }),
            },
            window,
            cx,
        );
    }
}

/// Whether `text` leaves a quote open: a space inside it is part of the word.
fn opens_quote(text: &str) -> bool {
    let quotes = |q: char| text.chars().filter(|c| *c == q).count();
    quotes('"') % 2 == 1 || quotes('\'') % 2 == 1
}

/// A word with the quotes around it taken off.
fn unquote(word: &str) -> String {
    for q in ['"', '\''] {
        if let Some(inner) = word.strip_prefix(q).and_then(|w| w.strip_suffix(q)) {
            return inner.to_owned();
        }
    }
    word.to_owned()
}

// ---- Drawing -------------------------------------------------------------------------------

/// A field of the form ([`ui::text_field`]), red with a problem.
fn field(
    input: &Entity<InputState>,
    mono: bool,
    problem: bool,
    suffix: Option<AnyElement>,
    window: &Window,
    cx: &App,
) -> gpui::Div {
    let look = ui::FieldLook {
        problem,
        ..Default::default()
    };
    ui::text_field(input, mono, look, None, suffix, window, cx).flex_1()
}

/// A form row: its label right-aligned in the 104 px column, what it holds beside it.
fn row(label: &'static str, value: impl IntoElement, cx: &App) -> gpui::Div {
    h_flex()
        .items_start()
        .gap(px(12.))
        .child(
            div()
                .w(px(LABELS))
                .flex_none()
                .flex()
                .justify_end()
                .child(text(13., 400, cx.theme().muted_foreground, label).line_height(px(28.))),
        )
        .child(v_flex().flex_1().min_w_0().gap(px(6.)).child(value))
}

fn hint(words: impl Into<SharedString>, cx: &App) -> gpui::Div {
    text(12., 400, States::current(cx).foreground_subtle.0, words).line_height(px(16.))
}

/// A problem's words under its field.
fn problem(field: Field, cx: &App) -> gpui::Div {
    text(
        12.,
        400,
        States::current(cx).failed.foreground.0,
        field.problem(),
    )
    .line_height(px(16.))
}

impl AddDialog {
    fn has(&self, field: Field) -> bool {
        self.add.problems.contains(&field)
    }

    fn form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let kind = self.add.fields().kind;
        let this = cx.weak_entity();
        let mode_ix = match kind {
            Kind::Url => 1,
            Kind::Command | Kind::Builtin => 0,
        };
        let mode = ui::segmented(
            "add-mode",
            &["Command", "URL"],
            mode_ix,
            &self.mode_focus,
            move |ix, _, cx| {
                let kind = match ix {
                    0 => Kind::Command,
                    _ => Kind::Url,
                };
                this.update(cx, |this, cx| this.set_kind(kind, cx)).ok();
            },
            window,
            cx,
        )
        .debug_selector(|| "add-mode".into());
        let mode_hint = match kind {
            Kind::Builtin => "Shipped with Armageddon; configure credentials after connecting",
            Kind::Command => "Armageddon starts the program and keeps it running",
            Kind::Url => "The bridge runs on its own and connects to Armageddon",
        };
        // The keyring, when register couldn't use it: the step's own problem line at its top, in
        // failed red after circle-alert, across the form's width; it wraps rather than leave the
        // dialog.
        let keyring = self.add.keyring.as_ref().map(|failure| {
            h_flex().debug_selector(|| "add-keyring".into()).child(
                ui::field_problem(Field::keyring(failure), cx)
                    .flex_1()
                    .min_w_0(),
            )
        });
        let mut form = v_flex()
            .mt(px(20.))
            .gap(px(12.))
            .children(keyring)
            .child(row(
                "Name",
                v_flex()
                    .gap(px(6.))
                    .child(
                        field(&self.name, false, self.has(Field::Name), None, window, cx)
                            .debug_selector(|| "add-name".into()),
                    )
                    .when(self.has(Field::Name), |s| s.child(problem(Field::Name, cx))),
                cx,
            ))
            .when(self.edit.is_none(), |s| {
                s.child(row(
                    "Mode",
                    v_flex()
                        .gap(px(6.))
                        .items_start()
                        .child(mode)
                        .child(hint(mode_hint, cx)),
                    cx,
                ))
            });
        form = match kind {
            Kind::Builtin => form.child(row("Bridge", self.builtin_picker(cx), cx)),
            Kind::Command => form
                .child(row(
                    "Program",
                    v_flex()
                        .gap(px(6.))
                        .child(
                            field(
                                &self.program,
                                true,
                                self.has(Field::Program),
                                None,
                                window,
                                cx,
                            )
                            .debug_selector(|| "add-program".into()),
                        )
                        .when(self.has(Field::Program), |s| {
                            s.child(problem(Field::Program, cx))
                        }),
                    cx,
                ))
                .child(row("Arguments", self.arguments(window, cx), cx))
                .child(row("Environment", self.environment(window, cx), cx))
                .child(row(
                    "Folder",
                    v_flex()
                        .gap(px(6.))
                        .child(field(
                            &self.folder,
                            true,
                            self.has(Field::Folder),
                            None,
                            window,
                            cx,
                        ))
                        .when(self.has(Field::Folder), |s| {
                            s.child(problem(Field::Folder, cx))
                        }),
                    cx,
                )),
            Kind::Url => {
                let form = form.child(row(
                    "Address",
                    v_flex()
                        .gap(px(6.))
                        .child(
                            field(
                                &self.address,
                                true,
                                self.has(Field::Address),
                                None,
                                window,
                                cx,
                            )
                            .debug_selector(|| "add-address".into()),
                        )
                        .when(self.has(Field::Address), |s| {
                            s.child(problem(Field::Address, cx))
                        }),
                    cx,
                ));
                if self.add.step == Step::Token {
                    form.child(row("Access token", self.token_row(window, cx), cx))
                } else {
                    form
                }
            }
        };
        form.when(self.has(Field::Form), |s| {
            s.child(
                h_flex()
                    .pl(px(LABELS + 12.))
                    .child(problem(Field::Form, cx)),
            )
        })
    }

    /// Read-only native bridge identity row shown in Edit connection.
    fn builtin_picker(&self, cx: &mut Context<Self>) -> gpui::Div {
        let fg = cx.theme().foreground;
        let selected = self.add.fields().builtin;
        let label = selected.map_or("Native", BuiltinBridge::label);
        h_flex()
            .h(px(32.))
            .gap(px(8.))
            .items_center()
            .when_some(selected, |s, builtin| {
                s.child(ui::builtin_logo(builtin, 20., cx))
            })
            .child(text(13., 400, fg, label))
    }

    fn arguments(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let theme = cx.theme();
        let states = States::current(cx);
        let subtle = states.foreground_subtle.0;
        let failed = states.failed.solid.0;
        let args = self.add.fields().args.clone();
        let chips = args.iter().enumerate().map(|(ix, arg)| {
            let wrong = self.add.problems.contains(&Field::Arg(ix));
            let shown =
                if self.edit.is_some() && (arg.is_empty() || arg.contains(['\r', '\t', '\n'])) {
                    format!("{arg:?}")
                } else {
                    arg.clone()
                };
            let whole = SharedString::from(shown.clone());
            // The chip's state (its hover, a bubble on its way) is its argument's: keyed by
            // place, the chip that slides into a removed one's place would take the removed
            // one's bubble (QA 9362966/02). Equal arguments are told apart by their count.
            let same = args[..ix].iter().filter(|a| *a == arg).count();
            let key = gpui::ElementId::Name(format!("arg:{same}:{arg}").into());
            // A chip never leaves the dialog: a long argument is cut with "…", its × (its icon's
            // width) kept whole, and the whole argument shows on hover.
            h_flex()
                .id(key)
                .debug_selector(move || format!("add-arg-{ix}"))
                .max_w_full()
                .min_w_0()
                .h(px(24.))
                .pl(px(8.))
                .pr(px(4.))
                .gap(px(4.))
                .rounded(px(6.))
                .bg(theme.secondary)
                .when(wrong, |s| s.border_1().border_color(failed))
                // As it will be passed: mono, as the chip, whole.
                .tooltip(ui::whole_text_tip(format!("add-arg-tip-{ix}"), whole))
                .child(
                    text(12., 400, theme.foreground, shown)
                        .mono()
                        .min_w_0()
                        .truncate()
                        .debug_selector(move || format!("add-arg-text-{ix}")),
                )
                .child(
                    div()
                        .id("remove")
                        .debug_selector(move || format!("add-arg-remove-{ix}"))
                        .cursor_pointer()
                        .child(icon("x", 12, subtle))
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_arg(ix, cx))),
                )
                .into_any_element()
        });
        let wrong_arg = self
            .add
            .problems
            .iter()
            .find(|p| matches!(p, Field::Arg(_)))
            .copied();
        let more: AnyElement = match &self.arg {
            // Backspace in an empty field takes the last argument back.
            Some(input) => div()
                .w(px(160.))
                .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                    let empty = this
                        .arg
                        .as_ref()
                        .is_some_and(|input| input.read(cx).value().is_empty());
                    if event.keystroke.key == "backspace" && empty {
                        let last = this.add.fields().args.len().saturating_sub(1);
                        this.remove_arg(last, cx);
                    }
                }))
                .child(field(input, true, false, None, window, cx))
                .into_any_element(),
            None => ui::icon_button_sized(
                "add-arg",
                "plus",
                IconSize::Small,
                &self.add_arg_focus,
                cx.theme().popover,
                window,
                cx,
            )
            .debug_selector(|| "add-arg".into())
            .on_click(cx.listener(|this, _, window, cx| this.open_arg(window, cx)))
            .into_any_element(),
        };
        v_flex()
            .gap(px(6.))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .min_h(px(28.))
                    .children(chips)
                    .child(more),
            )
            .children(wrong_arg.map(|f| problem(f, cx)))
    }

    /// The mock's `.env`: a row per variable (name, value with its lock, −), then Add variable.
    fn environment(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let link = cx.theme().link;
        let subtle = States::current(cx).foreground_subtle.0;
        let popover = cx.theme().popover;
        let mut rows = v_flex().gap(px(6.));
        for (ix, inputs) in self.env.iter().enumerate() {
            let Some(row) = self.add.fields().env.get(ix) else {
                continue;
            };
            let lock_icon = if row.secret { "lock" } else { "lock-open" };
            let lock_colour = if row.secret { link } else { subtle };
            let lock = div()
                .id(("env-lock", ix))
                .debug_selector(move || format!("add-env-lock-{ix}"))
                .track_focus(&inputs.lock)
                .relative()
                .rounded(px(4.))
                .cursor_pointer()
                .child(icon(lock_icon, 14, lock_colour))
                .when(ui::ring_shown(&inputs.lock, window), |s| {
                    s.child(ui::focus_ring_over(4., ui::field_fill(cx), cx))
                })
                .on_click(
                    cx.listener(move |this, _, window, cx| this.toggle_secret(ix, window, cx)),
                )
                .into_any_element();
            let wrong_name = self.add.problems.contains(&Field::EnvName(ix));
            let wrong_value = self.add.problems.contains(&Field::EnvValue(ix));
            rows = rows.child(
                h_flex()
                    .gap(px(6.))
                    // The mock's columns, 1fr and 1.2fr.
                    .child(
                        div()
                            .flex_grow(1.)
                            .flex_basis(px(0.))
                            .min_w_0()
                            .child(field(&inputs.name, true, wrong_name, None, window, cx)),
                    )
                    .child(div().flex_grow(1.2).flex_basis(px(0.)).min_w_0().child(
                        inputs.value.field(field(
                            &inputs.value,
                            true,
                            wrong_value,
                            Some(lock),
                            window,
                            cx,
                        )),
                    ))
                    .child(
                        ui::icon_button_sized(
                            ("env-remove", ix),
                            "minus",
                            IconSize::Small,
                            &inputs.remove,
                            popover,
                            window,
                            cx,
                        )
                        .debug_selector(move || format!("add-env-remove-{ix}"))
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.remove_variable(ix, window, cx),
                        )),
                    ),
            );
            for (wrong, f) in [
                (wrong_name, Field::EnvName(ix)),
                (wrong_value, Field::EnvValue(ix)),
            ] {
                if wrong {
                    rows = rows.child(problem(f, cx));
                }
            }
        }
        // Its own width, not the column's, so its ring holds the words; 4 px each side, the
        // words where the frame has them.
        rows.child(
            h_flex().child(
                h_flex()
                    .id("add-variable")
                    .debug_selector(|| "add-variable".into())
                    .track_focus(&self.add_var_focus)
                    .relative()
                    .rounded(px(6.))
                    .when(ui::ring_shown(&self.add_var_focus, window), |s| {
                        s.child(ui::focus_ring_over(6., popover, cx))
                    })
                    .h(px(24.))
                    .px(px(4.))
                    .ml(px(-4.))
                    .gap(px(6.))
                    .cursor_pointer()
                    .child(icon("plus", 14, link))
                    .child(text(13., 400, link, "Add variable"))
                    .on_click(cx.listener(|this, _, window, cx| this.add_variable(window, cx))),
            ),
        )
    }

    /// Step 2's token (the mock's `.token`): masked, or shown once revealed, then Reveal and
    /// Copy, and the note with Regenerate….
    fn token_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let theme = cx.theme();
        let fill = ui::field_fill(cx);
        // JetBrains Mono's 0.6 em advance and the mock's 0.08 em between, each dot at its own
        // place (see the page's token row).
        const DOT: f32 = 12. * (0.6 + 0.08);
        const DOTS: usize = 31;
        let value: AnyElement = match &self.token {
            Some(token) => text(12., 400, theme.foreground, token.expose().to_owned())
                .mono()
                .min_w_0()
                .truncate()
                .into_any_element(),
            None => div()
                .relative()
                .h(px(16.))
                .w(px(DOTS as f32 * DOT))
                .children((0..DOTS).map(|i| {
                    div()
                        .absolute()
                        .left(px(i as f32 * DOT))
                        .child(text(12., 400, theme.foreground, "•").mono())
                }))
                .into_any_element(),
        };
        let reveal_icon = if self.token.is_some() {
            "eye-off"
        } else {
            "eye"
        };
        let copy_icon = if self.copied { "check" } else { "copy" };
        let [reveal_focus, copy_focus] = self.token_focus.clone();
        v_flex()
            .gap(px(6.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .h(px(28.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .bg(fill)
                            .border_1()
                            .border_color(theme.input)
                            .debug_selector(|| "add-token".into())
                            .child(value),
                    )
                    .child(self.token_button(
                        "token-reveal",
                        reveal_icon,
                        "Reveal",
                        &reveal_focus,
                        |this, cx| this.reveal(cx),
                        window,
                        cx,
                    ))
                    .child(self.token_button(
                        "token-copy",
                        copy_icon,
                        "Copy",
                        &copy_focus,
                        |this, cx| this.copy(cx),
                        window,
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .child(hint("Paste it into the bridge's settings.\u{a0}", cx))
                    .child(
                        div().debug_selector(|| "add-regenerate".into()).child(
                            ui::button(
                                "add-regenerate",
                                "Regenerate…",
                                ButtonKind::Link,
                                ButtonHeight::Small,
                                store::acting("token-regenerate", cx),
                                cx,
                            )
                            .text_size(px(12.))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.regenerate(window, cx)),
                            ),
                        ),
                    ),
            )
    }

    /// The mock's `.btn.icon.filled` beside the token: Reveal or Copy, taking the click only
    /// when ready.
    #[allow(clippy::too_many_arguments)]
    fn token_button(
        &self,
        id: &'static str,
        name: &'static str,
        tip: &'static str,
        focus: &FocusHandle,
        act: fn(&mut AddDialog, &mut Context<AddDialog>),
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let state = if self.token_busy {
            ButtonState::Busy
        } else {
            store::acting(id, cx)
        };
        let button = if state == ButtonState::Ready {
            ui::icon_button(id, name, focus, cx.theme().popover, window, cx)
                .bg(cx.theme().secondary)
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| act(this, cx)))
                .into_any_element()
        } else {
            ui::icon_button_disabled(name, cx).into_any_element()
        };
        div().debug_selector(move || id.into()).child(button)
    }

    /// The last step (frames `bridge-add-3`, `-3-waiting`, `-3-error`).
    fn connect(&self, cx: &App) -> gpui::Div {
        let theme = cx.theme();
        let states = States::current(cx);
        let (known, _) = self.known(cx);
        let bridge = self.add.bridge(&known);
        let outcome = self.add.outcome(&known);
        let held = (outcome == Outcome::Failed)
            .then(|| self.held.clone())
            .flatten();
        let last = match (&held, bridge) {
            (Some(held), _) => held.last.clone(),
            (None, Some(bridge)) => words::last_step(bridge),
            (None, None) => Last {
                problems: Vec::new(),
                glyph: Glyph::Working,
                title: format!("Waiting for {} to connect…", self.add.fields().name.trim()),
                line: match self.add.fields().kind {
                    Kind::Builtin | Kind::Command => "This usually takes a few seconds".into(),
                    Kind::Url => "It connects once it has the token".into(),
                },
            },
        };
        let mark: AnyElement = match last.glyph {
            Glyph::Working => spinner(states.working.solid.0).into_any_element(),
            Glyph::Good => icon("circle-check", 28, states.good.foreground.0).into_any_element(),
            Glyph::Failed => icon("circle-x", 28, states.failed.foreground.0).into_any_element(),
            Glyph::Degraded => {
                icon("circle-dashed", 28, states.degraded.foreground.0).into_any_element()
            }
            Glyph::Needs => ui::dot(states.needs_you.solid.0)
                .size(px(12.))
                .into_any_element(),
            Glyph::None => div().into_any_element(),
        };
        let centre = v_flex()
            .items_center()
            .gap(px(4.))
            .pt(px(28.))
            .px(px(8.))
            .pb(px(8.))
            .child(div().mb(px(12.)).child(mark))
            .child(
                text(15., 600, theme.foreground, last.title.clone())
                    .line_height(px(22.))
                    .debug_selector(|| "add-title".into()),
            )
            .child(
                text(13., 400, theme.muted_foreground, last.line.clone())
                    .max_w(px(380.))
                    .text_center()
                    .whitespace_normal()
                    .debug_selector(|| "add-line".into()),
            );
        let facts = match (outcome, bridge) {
            (Outcome::Connected, Some(bridge)) => words::facts(bridge),
            _ => Vec::new(),
        };
        let can_fill = if theme.mode.is_dark() {
            theme.background
        } else {
            states.surface.0
        };
        let border = theme.border;
        v_flex()
            .child(centre)
            .when(!facts.is_empty(), |s| {
                s.child(
                    v_flex()
                        .mt(px(20.))
                        .rounded(px(10.))
                        .bg(can_fill)
                        .debug_selector(|| "add-facts".into())
                        .children(facts.into_iter().enumerate().map(|(ix, (what, said))| {
                            h_flex()
                                .relative()
                                .items_start()
                                .gap(px(12.))
                                .px(px(14.))
                                .py(px(10.))
                                .when(ix > 0, |s| {
                                    s.child(
                                        div()
                                            .absolute()
                                            .top_0()
                                            .left(px(14.))
                                            .right_0()
                                            .h(px(1.))
                                            .bg(border),
                                    )
                                })
                                .child(div().w(px(96.)).flex_none().child(text(
                                    13.,
                                    400,
                                    theme.muted_foreground,
                                    what,
                                )))
                                .child(
                                    text(13., 400, theme.foreground, said)
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal(),
                                )
                        })),
                )
            })
            .when_some(
                held.filter(|h| {
                    !h.last.problems.is_empty() || !h.lines.is_empty() || h.ended.is_some()
                }),
                |s, held| s.child(log_box(&held, cx)),
            )
    }

    fn footer(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let [before, last] = self.buttons.clone();
        let outcome = self.outcome(cx);
        let busy = self.add.busy();
        let busy = |state: ButtonState| {
            if busy && state == ButtonState::Ready {
                ButtonState::Busy
            } else {
                state
            }
        };
        type Act = fn(&mut AddDialog, &mut Window, &mut Context<AddDialog>);
        let back: Act = |this, window, cx| this.back(window, cx);
        let cancel: Act = |this, window, cx| this.cancel(window, cx);
        let main: Act = |this, window, cx| this.main(window, cx);
        let ready = ButtonState::Ready;
        // Each button's id, words and act, the main one's state too.
        type Before = Option<(&'static str, &'static str, Act)>;
        type Main = (&'static str, &'static str, ButtonState, Act);
        let (first, second): (Before, Main) = match (self.add.step, outcome) {
            (Step::Connect, Outcome::Connected) if self.needs_settings(cx) => {
                (None, ("add-open-settings", "Open settings", ready, main))
            }
            (Step::Connect, Outcome::Connected) => (None, ("add-done", "Done", ready, main)),
            (Step::Connect, Outcome::Waiting) => (
                Some(("add-back", "Back", back)),
                ("add-cancel", "Cancel", ready, cancel),
            ),
            (Step::Connect, Outcome::Failed) => (
                Some(("add-back", "Back", back)),
                (
                    "add-try-again",
                    "Try again",
                    busy(store::acting(self.try_again_id(), cx)),
                    main,
                ),
            ),
            (Step::Form, _) if self.choosing_kind => (
                Some(("add-cancel", "Cancel", cancel)),
                ("add-continue", "Continue", ready, main),
            ),
            (Step::Form, _) if self.add.registered().is_none() => (
                Some(("add-back", "Back", Self::return_to_kind)),
                ("add-continue", "Continue", self.continue_state(cx), main),
            ),
            (Step::Form, _) => (
                Some(("add-cancel", "Cancel", cancel)),
                ("add-continue", "Continue", self.continue_state(cx), main),
            ),
            (Step::Token, _) => (
                Some(("add-back", "Back", back)),
                ("add-continue", "Continue", self.continue_state(cx), main),
            ),
        };
        // Cancel while waiting is the second, and not the main one.
        let second_kind = if second.0 == "add-cancel" {
            ButtonKind::Secondary
        } else {
            ButtonKind::Primary
        };
        let mut buttons: Vec<AnyElement> = Vec::new();
        if let Some((id, label, act)) = first {
            buttons.push(footer_button(
                id,
                label,
                ButtonKind::Secondary,
                ready,
                &before,
                act,
                cx,
            ));
        }
        let (id, label, state, act) = second;
        buttons.push(footer_button(id, label, second_kind, state, &last, act, cx));
        h_flex()
            .mt(px(24.))
            .justify_end()
            .gap(px(8.))
            .children(buttons)
    }

    /// Continue: on the form, once it is filled and the daemon would take a register; busy
    /// while the flow's call is out.
    fn continue_state(&self, cx: &App) -> ButtonState {
        let state = store::acting("add-continue", cx);
        if self.add.step == Step::Form && !self.add.filled() {
            ButtonState::Disabled
        } else if self.add.busy() && state == ButtonState::Ready {
            ButtonState::Busy
        } else {
            state
        }
    }
}

/// A footer button: its click acts only when the button is ready.
fn footer_button(
    id: &'static str,
    label: &'static str,
    kind: ButtonKind,
    state: ButtonState,
    focus: &FocusHandle,
    act: fn(&mut AddDialog, &mut Window, &mut Context<AddDialog>),
    cx: &mut Context<AddDialog>,
) -> AnyElement {
    let button = ui::button(id, label, kind, ButtonHeight::Regular, state, cx).track_focus(focus);
    let button = if state == ButtonState::Ready {
        button.on_click(cx.listener(
            move |this: &mut AddDialog, e: &gpui::ClickEvent, window, cx| {
                if this.edit.is_none() || e.click_count() <= 1 {
                    act(this, window, cx)
                }
            },
        ))
    } else {
        button
    };
    div()
        .debug_selector(move || id.into())
        .child(button)
        .into_any_element()
}

/// The last step's spinner: the mock's `.spin`, 28 across in the working colour.
fn spinner(color: Hsla) -> impl IntoElement {
    ui::spinner_sized("add-spin", color, 28.)
}

/// The end of the log (the mock's `.errbox`): the bridge's lines as they came, a leading level
/// word in its colour, then how the program ended.
fn log_box(held: &Held, cx: &App) -> AnyElement {
    let states = States::current(cx);
    let muted = cx.theme().muted_foreground;
    let failed = states.failed.foreground.0;
    let warned = states.degraded.foreground.0;
    const SHOWN: usize = 6;
    let skip = held.lines.len().saturating_sub(SHOWN);
    let lines = held.lines.iter().skip(skip).map(|line| {
        let colour = match line.level {
            Some(LogLevel::Error) => Some(failed),
            Some(LogLevel::Warn) => Some(warned),
            _ => None,
        };
        let (word, rest) = match colour {
            Some(_) => level_split(line),
            None => (None, line.text.as_str()),
        };
        h_flex()
            .min_w_0()
            .children(word.map(|w| code(w.to_owned(), colour.unwrap_or(muted))))
            .child(code(rest.to_owned(), muted).truncate())
            .into_any_element()
    });
    v_flex()
        .mt(px(16.))
        .rounded(px(8.))
        .bg(states.code_background.0)
        .px(px(14.))
        .py(px(10.))
        .debug_selector(|| "add-log".into())
        .children(held.last.problems.iter().enumerate().map(|(ix, problem)| {
            code(problem.clone(), muted)
                .whitespace_normal()
                .flex_none()
                .debug_selector(move || format!("add-problem-{ix}"))
        }))
        .children(lines)
        .children(held.ended.clone().map(|e| code(e, muted)))
        .into_any_element()
}

/// The mock's `.errbox` text: JetBrains Mono 12 on 20 px lines.
fn code(words: impl Into<SharedString>, colour: Hsla) -> gpui::Div {
    text(12., 400, colour, words).mono().line_height(px(20.))
}

/// A line's leading level word, "error:" or "WARNING", apart from the rest (which keeps its
/// space), when the word is the one its level was read from.
fn level_split(line: &BridgeLine) -> (Option<&str>, &str) {
    let words: &[&str] = match line.level {
        Some(LogLevel::Error) => &["error", "err", "fatal"],
        Some(LogLevel::Warn) => &["warn", "warning"],
        _ => &[],
    };
    let first = line.text.split(' ').next().unwrap_or_default();
    let bare = first.trim_end_matches(':');
    match line.text.strip_prefix(first) {
        Some(rest) if !first.is_empty() && words.iter().any(|w| bare.eq_ignore_ascii_case(w)) => {
            (Some(first), rest)
        }
        _ => (None, &line.text),
    }
}

impl Render for AddDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.edit.is_some() {
            return self.edit_view(window, cx).into_any_element();
        }
        let (step, of) = self.add.counted();
        let step = if self.choosing_kind { 1 } else { step + 1 };
        let of = of + 1;
        let body = match self.add.step {
            Step::Form if self.choosing_kind => self.choose_kind(cx).into_any_element(),
            Step::Form | Step::Token => self.form(window, cx).into_any_element(),
            Step::Connect => {
                // Keep Back and Try again in reach even with five full-length problems.
                let max_height = window.viewport_size().height - px(220.);
                div()
                    .id("add-connection")
                    .max_h(max_height)
                    .overflow_y_scroll()
                    .child(self.connect(cx))
                    .into_any_element()
            }
        };
        let footer = self.footer(cx);
        let theme = cx.theme();
        v_flex()
            .id("add-bridge")
            .track_focus(&self.own)
            .debug_selector(|| "add-dialog".into())
            .child(
                h_flex()
                    .items_baseline()
                    .gap(px(12.))
                    .child(text(22., 600, theme.foreground, "Add bridge").line_height(px(28.)))
                    .child(
                        text(
                            12.,
                            400,
                            States::current(cx).foreground_subtle.0,
                            format!("Step {step} of {of}"),
                        )
                        .ml_auto()
                        .tabular()
                        .debug_selector(|| "add-step".into()),
                    ),
            )
            .child(body)
            .child(footer)
            .into_any_element()
    }
}

impl SettingsWindow {
    /// Add bridge…: opens for custom Command or URL bridges (the five native bridges are always
    /// shown directly on the Bridges page).
    pub fn open_add(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<AddDialog> {
        let settings = cx.weak_entity();
        let view = cx.new(|cx| {
            let mut dialog = AddDialog::new(Kind::Command, settings, window, cx);
            dialog.choosing_kind = true;
            dialog
        });
        open(view.clone(), window, cx);
        view
    }
}

/// Opens `view` on the dialog layer: Enter and Escape go to it, and a click outside does nothing.
fn open(view: Entity<AddDialog>, window: &mut Window, cx: &mut App) {
    let focus = view.read(cx).first_focus(cx);
    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let (enter, escape) = (view.clone(), view.clone());
        dialog
            .w(px(WIDTH))
            .close_button(false)
            .centered()
            .p(px(24.))
            .pb(px(20.))
            .bg(theme.popover)
            .border_0()
            .rounded(px(14.))
            .shadow(dialogs::shadow(theme.mode.is_dark()))
            .overlay_closable(false)
            .on_ok(move |_, window, cx| {
                enter.update(cx, |view, cx| view.enter(window, cx));
                false
            })
            .on_cancel(move |_, window, cx| {
                escape.update(cx, |view, cx| view.escape(window, cx));
                false
            })
            .child(view.clone())
    });
    focus.focus(window, cx);
}

/// What `--add` draws, for the pictures: frame `bridge-add-1`, `-2`, `-3`, `-3-waiting` or
/// `-3-error`, and the URL bridge's where it differs; and the first step in states no frame
/// draws: each keyring line, and a long argument's chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddFrame {
    Form(Kind),
    Token,
    Waiting(Kind),
    Connected(Kind),
    Failed,
    /// The first step after register refused for the keyring: `KeyringFailure::KNOWN[ix]`.
    Keyring(usize),
    LongArgument,
}

impl AddFrame {
    pub const WORDS: &str = "1, 1-url, 2, 3, 3-url, 3-waiting, 3-waiting-url, 3-error, \
        1-keyring-absent, 1-keyring-no_answer, 1-keyring-refused, 1-keyring-unreadable, \
        1-keyring-failed or 1-long-arg";

    pub fn from_words(words: &str) -> Option<Self> {
        if let Some(value) = words.strip_prefix("1-keyring-") {
            return KeyringFailure::KNOWN
                .iter()
                .position(|k| k.as_str() == value)
                .map(AddFrame::Keyring);
        }
        Some(match words {
            "1-long-arg" => AddFrame::LongArgument,
            "1" => AddFrame::Form(Kind::Command),
            "1-url" => AddFrame::Form(Kind::Url),
            "2" => AddFrame::Token,
            "3" => AddFrame::Connected(Kind::Command),
            "3-url" => AddFrame::Connected(Kind::Url),
            "3-waiting" => AddFrame::Waiting(Kind::Command),
            "3-waiting-url" => AddFrame::Waiting(Kind::Url),
            "3-error" => AddFrame::Failed,
            _ => return None,
        })
    }

    fn kind(self) -> Kind {
        match self {
            AddFrame::Form(kind) | AddFrame::Waiting(kind) | AddFrame::Connected(kind) => kind,
            AddFrame::Token => Kind::Url,
            AddFrame::Failed | AddFrame::Keyring(_) | AddFrame::LongArgument => Kind::Command,
        }
    }

    /// The form as the frames fill it in.
    fn fields(self) -> crate::bridges::add::Fields {
        use crate::bridges::add::Fields;
        let kind = self.kind();
        match kind {
            Kind::Builtin => Fields {
                name: "GitLab".into(),
                kind,
                builtin: Some(BuiltinBridge::Gitlab),
                ..Fields::default()
            },
            Kind::Command => Fields {
                name: "Confluence".into(),
                kind,
                builtin: None,
                program: "~/bin/confluence-bridge".into(),
                args: if self == AddFrame::LongArgument {
                    vec![
                        "--site".into(),
                        "acme.atlassian.net".into(),
                        // As typed, no ligature: QA 453b516's chips-ligature.
                        "a>=b->c!=d".into(),
                        // 200 characters, no space: its bubble wraps (QA 453b516/03).
                        "--cql=space=OPS,PLATFORM,PAYMENTS;type=page;lastmodified>now(-30d);label!=archived,draft;order=lastm\
                         odified-desc;limit=500;expand=body.storage,version,ancestors,space,history.lastUpdated;cursor=r4Nd0m"
                            .into(),
                    ]
                } else {
                    vec!["--site".into(), "acme.atlassian.net".into()]
                },
                env: vec![
                    EnvRow {
                        name: "CONFLUENCE_USER".into(),
                        value: "zed@acme.dev".to_owned().into(),
                        secret: false,
                        kept: false,
                    },
                    // Twelve characters, as the frame's dots: not a token.
                    EnvRow {
                        name: "CONFLUENCE_TOKEN".into(),
                        value: "not-a-secret".to_owned().into(),
                        secret: true,
                        kept: false,
                    },
                ],
                folder: String::new(),
                address: String::new(),
            },
            Kind::Url => Fields {
                name: "Confluence".into(),
                kind,
                address: "http://127.0.0.1:47830".into(),
                ..Fields::default()
            },
        }
    }

    /// The flow's own bridge as the frame shows it, under the id a second Confluence takes.
    fn bridge(self) -> Option<Bridge> {
        let mode = match self.kind() {
            Kind::Builtin => serde_json::json!({"mode": "builtin", "builtin": "gitlab"}),
            Kind::Command => {
                serde_json::json!({"mode": "command", "program": "~/bin/confluence-bridge",
                "args": ["--site", "acme.atlassian.net"]})
            }
            Kind::Url => serde_json::json!({"mode": "url", "base_url": "http://127.0.0.1:47830"}),
        };
        let (status, hello) = match self {
            AddFrame::Form(_) | AddFrame::Token | AddFrame::Keyring(_) | AddFrame::LongArgument => {
                return None;
            }
            AddFrame::Waiting(_) => (
                serde_json::json!({"state": "starting", "since": "2026-12-15T11:23:58Z"}),
                serde_json::Value::Null,
            ),
            AddFrame::Connected(_) => (
                serde_json::json!({"state": "ok", "since": "2026-12-15T11:23:59Z"}),
                serde_json::json!({
                    "at": "2026-12-15T11:23:59Z", "protocol": "1.0", "name": "confluence-bridge",
                    "version": "0.3.1", "system": "confluence",
                    "account": {"id": "557058:zzz", "name": "zzz"},
                    "scopes": [
                        {"id": "comments", "label": "Page comments", "kind": "space", "interval_seconds": 60},
                        {"id": "mentions", "label": "Mentions of @zzz", "kind": "search", "interval_seconds": 120},
                    ],
                    "event_kinds": ["message.mention", "message.thread_reply"],
                    "action_kinds": [
                        {"kind": "comment.create", "label": "Comment on a page"},
                        {"kind": "message.reply", "label": "Reply to a comment"},
                    ],
                    "request_kinds": [
                        {"kind": "scan"}, {"kind": "search", "label": "Search pages"},
                        {"kind": "object", "label": "Read a page"}, {"kind": "test.ping"},
                    ],
                    "has_settings": false,
                }),
            ),
            AddFrame::Failed => (
                serde_json::json!({
                    "state": "exited", "since": "2026-12-15T11:23:59Z",
                    "exit": {"kind": "code", "code": 2}, "started_at": "2026-12-15T11:23:58.600Z",
                    "said_hello": false,
                    "last_lines": [{"stream": "stderr", "seq": 1, "at": "2026-12-15T11:23:58.900Z",
                        "level": "error", "text": "error: CONFLUENCE_BASE_URL is not set"}],
                }),
                serde_json::Value::Null,
            ),
        };
        let bridge = serde_json::json!({
            "id": "confluence-2", "name": "Confluence", "mode": mode, "enabled": true,
            "registered_at": "2026-12-15T11:23:58Z", "status": status, "hello": hello,
            "coverage": {"fresh": 0, "stale": 0, "broken": 0, "archived": 0},
        });
        match serde_json::from_value(bridge) {
            Ok(bridge) => Some(bridge),
            Err(e) => {
                eprintln!("armageddon: the --add picture's bridge doesn't read: {e}");
                None
            }
        }
    }
}

impl SettingsWindow {
    /// Add bridge, opened at `frame` for its picture.
    pub fn open_add_at(&mut self, frame: AddFrame, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.open_add(window, cx);
        view.update(cx, |view, cx| {
            view.choosing_kind = false;
            let pictured = frame.bridge();
            let id = pictured.as_ref().map(|b| b.id.clone()).or_else(|| {
                (frame == AddFrame::Token)
                    .then(|| "confluence-2".parse().ok())
                    .flatten()
            });
            let step = match frame {
                AddFrame::Form(_) | AddFrame::Keyring(_) | AddFrame::LongArgument => Step::Form,
                AddFrame::Token => Step::Token,
                _ => Step::Connect,
            };
            view.add = Add::at(step, frame.fields(), id);
            if let AddFrame::Keyring(ix) = frame {
                view.add.keyring = KeyringFailure::KNOWN.get(ix).cloned();
            }
            view.settled = step;
            view.pictured = pictured;
            view.show_fields(window, cx);
            view.look(window, cx);
            // As after Continue: the dialog's own, so nothing shows a ring until Tab.
            match frame {
                AddFrame::Form(Kind::Command) | AddFrame::Keyring(_) | AddFrame::LongArgument => {
                    view.program.focus_handle(cx).focus(window, cx)
                }
                AddFrame::Form(Kind::Url) => {}
                _ => view.own.focus(window, cx),
            }
        });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use armageddon_proto::local_api::wire::Response;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use serde_json::{Value, json};

    use super::*;
    use crate::api::fake::FakeDaemon;
    use crate::bridges::add::Fields;
    use crate::settings_window::tests::{click, has_dialog, id, live, rooted, states, until};

    struct Adding {
        dir: tempfile::TempDir,
        daemon: FakeDaemon,
        store: Entity<Store>,
        view: Entity<SettingsWindow>,
        dialog: Entity<AddDialog>,
    }

    /// The app on the fake daemon, Settings at Bridges, Add bridge open in `kind`'s mode.
    async fn adding(kind: Kind, cx: &mut TestAppContext) -> (Adding, &mut VisualTestContext) {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
        let (view, cx) = rooted(Page::Bridges, cx);
        let dialog = cx.update(|window, cx| view.update(cx, |v, cx| v.open_add(window, cx)));
        cx.update(|w, cx| {
            dialog.update(cx, |d, cx| {
                d.set_kind(kind, cx);
                d.main(w, cx);
            })
        });
        cx.run_until_parked();
        let adding = Adding {
            dir,
            daemon,
            store,
            view,
            dialog,
        };
        (adding, cx)
    }

    /// Fills the form's inputs with `fill`'s fields, as if typed.
    fn fill(
        dialog: &Entity<AddDialog>,
        cx: &mut VisualTestContext,
        fill: impl FnOnce(&mut Fields),
    ) {
        cx.update(|window, cx| {
            dialog.update(cx, |d, cx| {
                fill(d.add.fields_mut());
                d.show_fields(window, cx);
            })
        });
        cx.run_until_parked();
    }

    fn command(f: &mut Fields) {
        f.name = "Confluence".into();
        f.program = "~/bin/confluence-bridge".into();
        f.args = vec!["--site".into(), "acme.atlassian.net".into()];
    }

    fn url(f: &mut Fields) {
        f.name = "Confluence".into();
        f.address = "http://127.0.0.1:47830".into();
    }

    /// Each `method` request's params, in order.
    fn sent(daemon: &FakeDaemon, method: &str) -> Vec<Value> {
        daemon
            .received()
            .into_iter()
            .filter(|r| r.method == method)
            .map(|r| r.params)
            .collect()
    }

    /// Pushes `bridge` on the bridges topic at `seq` (the example snapshot is at 412).
    fn push(daemon: &FakeDaemon, seq: u64, bridge: Value) {
        let line = json!({"topic": "bridges", "seq": seq, "data": {"change": "changed", "bridge": bridge}});
        let mut line = serde_json::to_vec(&line).unwrap();
        line.push(b'\n');
        daemon.send(&line).unwrap();
    }

    /// A second Confluence, as the daemon shows it: `status` and, when connected, a hello.
    fn confluence_2(mode: Value, status: Value, hello: bool) -> Value {
        let mut bridge = json!({
            "id": "confluence-2", "name": "Confluence", "mode": mode, "enabled": true,
            "registered_at": "2026-12-15T11:24:00Z", "status": status,
            "coverage": {"fresh": 0, "stale": 0, "broken": 0, "archived": 0},
        });
        if hello {
            bridge["hello"] = json!({
                "at": "2026-12-15T11:24:01Z", "protocol": "1.0", "name": "confluence-bridge",
                "version": "0.3.1", "system": "confluence", "scopes": [], "event_kinds": [],
                "action_kinds": [], "request_kinds": [], "has_settings": false,
            });
        }
        bridge
    }

    fn command_mode() -> Value {
        json!({"mode": "command", "program": "~/bin/confluence-bridge",
            "args": ["--site", "acme.atlassian.net"], "env": []})
    }

    fn flow<R>(
        dialog: &Entity<AddDialog>,
        cx: &mut VisualTestContext,
        read: impl FnOnce(&AddDialog, &App) -> R,
    ) -> R {
        cx.update(|_, cx| read(dialog.read(cx), cx))
    }

    #[gpui::test]
    fn add_bridge_opens_the_dialog_and_escape_closes_it(cx: &mut TestAppContext) {
        let (_view, cx) = states("inbox.json", Page::Bridges, cx);
        click(cx, "add-bridge");
        assert!(has_dialog(cx));
        assert!(cx.debug_bounds("add-dialog").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!has_dialog(cx));
    }

    #[gpui::test]
    async fn go_keys_are_text_in_a_bridge_name(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        cx.simulate_keystrokes("g a g i g p g v g w g");
        assert_eq!(
            flow(&a.dialog, cx, |d, _| d.add.fields().name.clone()),
            "gagigpgvgwg"
        );
        assert!(!cx.update(|w, _| w.has_pending_keystrokes()));
    }

    /// What is typed reaches the flow: the name as it is typed, and Continue disabled until
    /// the form is filled.
    #[gpui::test]
    async fn what_is_typed_is_what_is_sent(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        let continue_state =
            |cx: &mut VisualTestContext| flow(&a.dialog, cx, |d, cx| d.continue_state(cx));
        assert_eq!(continue_state(cx), ButtonState::Disabled);
        cx.simulate_input("Confluence");
        cx.run_until_parked();
        assert_eq!(
            flow(&a.dialog, cx, |d, _| d.add.fields().name.clone()),
            "Confluence"
        );
        fill(&a.dialog, cx, |f| {
            f.program = "~/bin/confluence-bridge".into()
        });
        assert_eq!(continue_state(cx), ButtonState::Ready);

        // The `+`: a word and a space make an argument, quotes keep a space in one, and
        // Backspace in the empty field takes the last back.
        click(cx, "add-arg");
        cx.simulate_input("--site ");
        cx.simulate_input("\"Acme Wiki\" ");
        cx.simulate_input("extra ");
        cx.run_until_parked();
        let args =
            |cx: &mut VisualTestContext| flow(&a.dialog, cx, |d, _| d.add.fields().args.clone());
        assert_eq!(args(cx), ["--site", "Acme Wiki", "extra"]);
        cx.simulate_keystrokes("backspace");
        assert_eq!(args(cx), ["--site", "Acme Wiki"]);

        // Enter in a field is Continue.
        cx.update(|window, cx| {
            let name = a.dialog.read(cx).name.clone();
            name.update(cx, |n, cx| n.focus(window, cx));
        });
        cx.simulate_keystrokes("enter");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        let sent = sent(&a.daemon, "bridges.register");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["name"], "Confluence");
        assert_eq!(sent[0]["mode"]["program"], "~/bin/confluence-bridge");
        assert_eq!(sent[0]["mode"]["args"], json!(["--site", "Acme Wiki"]));
    }

    /// A command bridge: the form, then the last step ("2 of 2"), which follows the bridge until
    /// it says hello; Done shows its page. Its id is the next free one: Confluence is taken.
    #[gpui::test]
    async fn a_command_bridge_registers_then_connects_in_two_steps(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, command);
        assert_eq!(flow(&a.dialog, cx, |d, _| d.add.counted()), (1, 2));
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        let sent = sent(&a.daemon, "bridges.register");
        assert_eq!(sent[0]["id"], "confluence-2");
        assert_eq!(
            sent[0]["mode"]["args"],
            json!(["--site", "acme.atlassian.net"])
        );
        assert_eq!(flow(&a.dialog, cx, |d, _| d.add.counted()), (2, 2));
        assert_eq!(flow(&a.dialog, cx, |d, cx| d.outcome(cx)), Outcome::Waiting);

        let starting = json!({"state": "starting", "since": "2026-12-15T11:24:00Z"});
        push(
            &a.daemon,
            413,
            confluence_2(command_mode(), starting, false),
        );
        let ok = json!({"state": "ok", "since": "2026-12-15T11:24:01Z"});
        push(&a.daemon, 414, confluence_2(command_mode(), ok, true));
        until(&a.dialog, cx, |d| {
            d.held.is_none() && d.add.registered().is_some()
        })
        .await;
        until(&a.store, cx, |s| {
            s.bridges()
                .iter()
                .any(|b| b.hello.is_some() && b.id == id("confluence-2"))
        })
        .await;
        assert_eq!(
            flow(&a.dialog, cx, |d, cx| d.outcome(cx)),
            Outcome::Connected
        );

        click(cx, "add-done");
        assert!(!has_dialog(cx));
        let page = cx.update(|_, cx| a.view.read(cx).page.clone());
        assert_eq!(page, Page::Bridge(id("confluence-2")));
    }

    /// Confluence's settings (`fixtures/app/settings/confluence.json`), as `bridges.settings_get`
    /// answers them.
    pub(crate) fn confluence_settings() -> Response {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/app/settings/confluence.json"
        );
        let settings: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        serde_json::from_value(json!({"id": 0, "result": settings})).unwrap()
    }

    /// A bridge that connects needing its settings ends the flow with Open settings: the
    /// dialog closes on its page, with its first empty field that needs a value focused.
    #[gpui::test]
    async fn a_bridge_that_needs_settings_ends_with_open_settings(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        a.daemon
            .answer_with("bridges.settings_get", confluence_settings());
        fill(&a.dialog, cx, command);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.registered().is_some()).await;
        let needs = json!({"state": "needs_settings", "since": "2026-12-15T11:24:01Z",
            "message": "Needs a base URL and a token"});
        let mut bridge = confluence_2(command_mode(), needs, true);
        bridge["hello"]["has_settings"] = json!(true);
        push(&a.daemon, 413, bridge);
        until(&a.store, cx, |s| {
            s.bridges()
                .iter()
                .any(|b| b.hello.is_some() && b.id == id("confluence-2"))
        })
        .await;
        cx.run_until_parked();
        assert!(cx.debug_bounds("add-done").is_none());

        click(cx, "add-open-settings");
        assert!(!has_dialog(cx));
        let page = cx.update(|_, cx| a.view.read(cx).page.clone());
        assert_eq!(page, Page::Bridge(id("confluence-2")));
        let form = cx.update(|_, cx| a.view.read(cx).forms.get(&id("confluence-2")).cloned());
        let form = form.expect("its form");
        until(&form, cx, |f| f.form().is_some()).await;
        cx.run_until_parked();
        let focused = cx.update(|window, cx| {
            let form = form.read(cx);
            let ix = form.form().and_then(|f| f.find("base_url"));
            ix.and_then(|ix| form.text_of(ix))
                .is_some_and(|input| input.focus_handle(cx).is_focused(window))
        });
        assert!(focused, "Base URL takes the focus");
        assert_eq!(
            sent(&a.daemon, "bridges.settings_get")[0]["id"],
            "confluence-2"
        );
    }

    /// A URL bridge: its name and address, then its token ("2 of 3"), then the last step. The
    /// token is asked for on Reveal, and goes as soon as its step does.
    #[gpui::test]
    async fn a_url_bridge_takes_three_steps_and_its_token_goes_with_step_two(
        cx: &mut TestAppContext,
    ) {
        let (a, cx) = adding(Kind::Url, cx).await;
        fill(&a.dialog, cx, url);
        assert_eq!(flow(&a.dialog, cx, |d, _| d.add.counted()), (1, 3));
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Token).await;
        assert_eq!(
            sent(&a.daemon, "bridges.register")[0]["mode"]["base_url"],
            "http://127.0.0.1:47830"
        );
        assert_eq!(flow(&a.dialog, cx, |d, _| d.add.counted()), (2, 3));
        assert!(
            sent(&a.daemon, "bridges.token").is_empty(),
            "asked for only on Reveal"
        );

        click(cx, "token-reveal");
        until(&a.dialog, cx, |d| d.token.is_some()).await;
        click(cx, "add-back");
        assert!(
            flow(&a.dialog, cx, |d, _| d.token.is_none()),
            "Back drops it"
        );

        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Token).await;
        click(cx, "token-reveal");
        until(&a.dialog, cx, |d| d.token.is_some()).await;
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        assert!(
            flow(&a.dialog, cx, |d, _| d.token.is_none()),
            "Continue drops it"
        );
        assert_eq!(flow(&a.dialog, cx, |d, _| d.add.counted()), (3, 3));
        assert_eq!(sent(&a.daemon, "bridges.register").len(), 1);
        assert!(
            sent(&a.daemon, "bridges.update").is_empty(),
            "nothing changed"
        );
    }

    /// Back, a change, Continue: the bridge registered is updated, never registered again.
    #[gpui::test]
    async fn back_then_continue_updates_and_never_registers_again(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, command);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        click(cx, "add-back");
        fill(&a.dialog, cx, |f| {
            f.program = "/opt/confluence-bridge".into()
        });
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| {
            d.add.step == Step::Connect && !d.add.busy()
        })
        .await;
        let updates = sent(&a.daemon, "bridges.update");
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0]["id"], "confluence-2");
        assert_eq!(updates[0]["mode"]["program"], "/opt/confluence-bridge");
        assert_eq!(sent(&a.daemon, "bridges.register").len(), 1);
    }

    /// Focuses footer button `ix` (0 the one before the last), as Tab would.
    fn focus_footer(dialog: &Entity<AddDialog>, ix: usize, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            let focus = dialog.read(cx).buttons[ix].clone();
            focus.focus(window, cx);
        });
        cx.run_until_parked();
    }

    /// QA 8f779cc/01: Continue then Back from the keyboard. The footer's focus doesn't stay on
    /// what is now Cancel: Back puts it in the field last typed in, and Enter goes on, updating
    /// the bridge it registered and removing nothing.
    #[gpui::test]
    async fn back_from_the_keyboard_then_enter_goes_on_and_removes_nothing(
        cx: &mut TestAppContext,
    ) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, |f| {
            command(f);
            f.program.clear();
        });
        cx.update(|window, cx| {
            let program = a.dialog.read(cx).program.clone();
            program.update(cx, |p, cx| p.focus(window, cx));
        });
        cx.simulate_input("~/bin/confluence-bridge");
        focus_footer(&a.dialog, 1, cx);
        cx.simulate_keystrokes("enter");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        until(&a.dialog, cx, |d| d.add.registered().is_some()).await;

        focus_footer(&a.dialog, 0, cx);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(flow(&a.dialog, cx, |d, _| d.add.step), Step::Form);
        let (program, footer) = cx.update(|window, cx| {
            let d = a.dialog.read(cx);
            (
                d.program.focus_handle(cx).is_focused(window),
                d.footer_focused(window),
            )
        });
        assert!(program, "Back puts the focus in the field last typed in");
        assert!(!footer);

        // Typed where the focus is, then Enter: Continue, with the edit.
        cx.simulate_input("-2");
        cx.simulate_keystrokes("enter");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        assert!(has_dialog(cx));
        assert!(sent(&a.daemon, "bridges.remove").is_empty());
        assert_eq!(sent(&a.daemon, "bridges.register").len(), 1);
        until(&a.dialog, cx, |d| !d.add.busy()).await;
        let update = sent(&a.daemon, "bridges.update");
        assert_eq!(update.len(), 1);
        assert_eq!(update[0]["mode"]["program"], "~/bin/confluence-bridge-2");
    }

    /// QA 8f779cc/01: Continue from the keyboard opens the waiting step with nothing in the
    /// footer focused, so a second Enter presses nothing: its Cancel would remove the bridge.
    #[gpui::test]
    async fn enter_in_the_waiting_step_sends_nothing(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, command);
        focus_footer(&a.dialog, 1, cx);
        cx.simulate_keystrokes("enter");
        until(&a.dialog, cx, |d| d.add.registered().is_some()).await;
        assert_eq!(flow(&a.dialog, cx, |d, cx| d.outcome(cx)), Outcome::Waiting);
        assert!(!cx.update(|window, cx| a.dialog.read(cx).footer_focused(window)));
        let before = a.daemon.received().len();

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(has_dialog(cx));
        assert_eq!(a.daemon.received().len(), before, "Enter sent nothing");
    }

    /// QA 8f779cc/03: the Mode switch, Arguments' `+`, Add variable and a variable's lock each
    /// show the focus ring when the keyboard focuses them, painted over the dialog, not under
    /// it.
    #[gpui::test]
    async fn every_tab_stop_of_the_form_shows_its_ring(cx: &mut TestAppContext) {
        use crate::ui::tests::{bounds, key_focus, outline};
        let (a, cx) = adding(Kind::Command, cx).await;
        click(cx, "add-variable");
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        let (ring, popover) = cx.update(|_, cx| (cx.theme().ring, cx.theme().popover));
        let stops = cx.update(|_, cx| {
            let d = a.dialog.read(cx);
            [
                ("add-mode", d.mode_focus.clone()),
                ("add-arg", d.add_arg_focus.clone()),
                ("add-variable", d.add_var_focus.clone()),
                ("add-env-lock-0", d.env[0].lock.clone()),
            ]
        });
        for (selector, focus) in stops {
            key_focus(cx, focus);
            let (colour, widths, order) =
                outline(cx, selector, 4.).unwrap_or_else(|| panic!("{selector}: no ring"));
            assert_eq!((colour, widths), (ring, [2.; 4]), "{selector}");
            // The dialog's surface: the popover fill under the control.
            let at = bounds(cx, selector);
            let surface = cx.update(|window, _| {
                let scale = window.scale_factor();
                let at = at.scale(scale);
                window
                    .painted_quads()
                    .iter()
                    .enumerate()
                    .filter(|(_, q)| {
                        q.background.as_solid() == Some(popover)
                            && q.corner_radii.top_left.0 == 14. * scale
                            && q.bounds.contains(&at.origin)
                    })
                    .map(|(ix, q)| (q.order, ix))
                    .max()
            });
            let surface = surface.unwrap_or_else(|| panic!("{selector}: no dialog under it"));
            assert!(
                order > surface,
                "{selector}: ring {order:?} under the dialog {surface:?}"
            );
        }
    }

    /// Cancel, once registered: the dialog closes at once, and the bridge is removed.
    #[gpui::test]
    async fn cancel_removes_what_it_registered(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, command);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        click(cx, "add-cancel");
        assert!(!has_dialog(cx));
        assert!(a.daemon.wait_for("bridges.remove", 1));
        assert_eq!(sent(&a.daemon, "bridges.remove")[0]["id"], "confluence-2");
    }

    /// Whatever could still send `bridges.remove` has had its moment.
    fn settle(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(150));
        cx.run_until_parked();
    }

    /// Escape while the last step waits is Cancel: the bridge is removed.
    #[gpui::test]
    async fn escape_while_waiting_removes_what_it_registered(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, command);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        assert_eq!(flow(&a.dialog, cx, |d, cx| d.outcome(cx)), Outcome::Waiting);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!has_dialog(cx));
        assert!(a.daemon.wait_for("bridges.remove", 1));
        assert_eq!(sent(&a.daemon, "bridges.remove")[0]["id"], "confluence-2");
    }

    /// Escape once connected is Close, as Done: the bridge stays, and Settings shows its page.
    #[gpui::test]
    async fn escape_once_connected_keeps_the_bridge(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, command);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.registered().is_some()).await;
        let ok = json!({"state": "ok", "since": "2026-12-15T11:24:01Z"});
        push(&a.daemon, 413, confluence_2(command_mode(), ok, true));
        until(&a.store, cx, |s| {
            s.bridges()
                .iter()
                .any(|b| b.hello.is_some() && b.id == id("confluence-2"))
        })
        .await;
        cx.run_until_parked();
        assert!(cx.debug_bounds("add-done").is_some());
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(!has_dialog(cx));
        assert_eq!(sent(&a.daemon, "bridges.remove").len(), 0);
        let page = cx.update(|_, cx| a.view.read(cx).page.clone());
        assert_eq!(page, Page::Bridge(id("confluence-2")));
    }

    /// Escape on a connected bridge that needs its settings is Close, never Open settings: the
    /// bridge stays, and Settings stays on the Bridges list.
    #[gpui::test]
    async fn escape_needing_settings_keeps_the_bridge_on_the_list(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        a.daemon
            .answer_with("bridges.settings_get", confluence_settings());
        fill(&a.dialog, cx, command);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.registered().is_some()).await;
        let needs = json!({"state": "needs_settings", "since": "2026-12-15T11:24:01Z",
            "message": "Needs a base URL and a token"});
        let mut bridge = confluence_2(command_mode(), needs, true);
        bridge["hello"]["has_settings"] = json!(true);
        push(&a.daemon, 413, bridge);
        until(&a.store, cx, |s| {
            s.bridges()
                .iter()
                .any(|b| b.hello.is_some() && b.id == id("confluence-2"))
        })
        .await;
        cx.run_until_parked();
        assert!(cx.debug_bounds("add-open-settings").is_some());
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(!has_dialog(cx));
        assert_eq!(sent(&a.daemon, "bridges.remove").len(), 0);
        let page = cx.update(|_, cx| a.view.read(cx).page.clone());
        assert_eq!(page, Page::Bridges);
    }

    #[gpui::test]
    async fn a_refused_hello_wraps_and_leaves_try_again_in_reach(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        cx.simulate_resize(gpui::size(px(1024.), px(680.)));
        fill(&a.dialog, cx, command);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        let problem = json!({"path":"p".repeat(300),"message":"m".repeat(300)});
        let mut refusal = json!({"at":"2026-12-15T11:24:01Z","problems":[problem]});
        let starting = |r: &Value| json!({"state":"starting","since":"2026-12-15T11:24:00Z","hello_refused":r});
        push(
            &a.daemon,
            413,
            confluence_2(command_mode(), starting(&refusal), false),
        );
        let received = |count| {
            move |s: &Store| {
                s.bridges().iter().any(|b| {
                b.id == id("confluence-2") && matches!(&b.status,
                    BridgeStatus::Starting { hello_refused: Some(r), .. } if r.problems.len() == count)
            })
            }
        };
        until(&a.store, cx, received(1)).await;
        let last = flow(&a.dialog, cx, |d, _| d.held.as_ref().unwrap().last.clone());
        assert!(last.line.starts_with("Its hello was refused: p"));
        let line = cx.debug_bounds("add-line").unwrap();
        assert!(
            line.size.width <= px(380.) && line.size.height > px(100.),
            "{line:?}"
        );
        assert!(cx.debug_bounds("add-try-again").unwrap().bottom() <= px(680.));
        refusal["problems"] = json!(vec![problem; 5]);
        push(
            &a.daemon,
            414,
            confluence_2(command_mode(), starting(&refusal), false),
        );
        until(&a.store, cx, received(5)).await;
        let last = flow(&a.dialog, cx, |d, _| d.held.as_ref().unwrap().last.clone());
        assert_eq!(last.line, "Its hello was refused");
        assert_eq!(last.problems.len(), 5);
        let first = cx.debug_bounds("add-problem-0").unwrap();
        let retry = cx.debug_bounds("add-try-again").unwrap();
        assert!(
            first.size.width <= px(WIDTH - 48.) && first.size.height > px(100.),
            "{first:?}"
        );
        assert!(cx.debug_bounds("add-dialog").unwrap().top() >= px(0.));
        assert!(retry.bottom() <= px(680.), "{retry:?}");
        let exited = json!({"state":"exited","since":"2026-12-15T11:24:02Z","exit":{"kind":"code","code":2},
            "started_at":"2026-12-15T11:24:00Z","said_hello":false,"hello_refused":refusal});
        push(&a.daemon, 415, confluence_2(command_mode(), exited, false));
        until(&a.store, cx, |s| {
            s.bridges().iter().any(|b| {
                b.id == id("confluence-2") && matches!(b.status, BridgeStatus::Exited { .. })
            })
        })
        .await;
        assert_eq!(
            flow(&a.dialog, cx, |d, _| d.held.as_ref().unwrap().last.clone()),
            last
        );
        click(cx, "add-try-again");
        assert!(a.daemon.wait_for("bridges.restart", 1));
    }

    /// The last step holds a failure, with the end of the log; Try again restarts a command
    /// bridge, and tests a URL one.
    #[gpui::test]
    async fn try_again_restarts_a_command_bridge(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, command);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        let exited = json!({"state": "exited", "since": "2026-12-15T11:24:01Z",
            "exit": {"kind": "code", "code": 2}, "started_at": "2026-12-15T11:24:00.600Z",
            "said_hello": false, "last_lines": [{"stream": "stderr", "seq": 1,
            "at": "2026-12-15T11:24:00.900Z", "level": "error",
            "text": "error: CONFLUENCE_BASE_URL is not set"}]});
        push(&a.daemon, 413, confluence_2(command_mode(), exited, false));
        until(&a.dialog, cx, |d| d.held.is_some()).await;
        let held = flow(&a.dialog, cx, |d, _| d.held.clone()).unwrap();
        assert_eq!(
            held.ended.as_deref(),
            Some("exited with status 2 after 0.4 s")
        );
        assert_eq!(held.lines.len(), 1);
        assert!(cx.debug_bounds("add-log").is_some());
        click(cx, "add-try-again");
        assert!(a.daemon.wait_for("bridges.restart", 1));
        assert_eq!(sent(&a.daemon, "bridges.restart")[0]["id"], "confluence-2");
        assert!(
            flow(&a.dialog, cx, |d, _| d.held.is_none()),
            "Try again lets the failure go"
        );
    }

    #[gpui::test]
    async fn try_again_tests_a_url_bridge(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Url, cx).await;
        fill(&a.dialog, cx, url);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Token).await;
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        let mode = json!({"mode": "url", "base_url": "http://127.0.0.1:47830"});
        let unreachable =
            json!({"state": "unreachable", "since": "2026-12-15T11:24:01Z", "failures": 3});
        push(&a.daemon, 413, confluence_2(mode, unreachable, true));
        until(&a.dialog, cx, |d| d.held.is_some()).await;
        click(cx, "add-try-again");
        assert!(a.daemon.wait_for("bridges.test", 1));
        assert!(sent(&a.daemon, "bridges.restart").is_empty());
    }

    /// invalid_params: each problem at its field, the error's own path too; nothing moves on.
    #[gpui::test]
    async fn invalid_params_are_said_at_their_fields(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        let refusal: Response = serde_json::from_value(json!({"id": 0, "error": {
        "code": "invalid_params", "message": "2 problems", "path": "name",
        "problems": [
            {"path": "mode.program", "message": "no such file"},
            {"path": "mode.args[1]", "message": "not UTF-8"},
        ]}}))
        .unwrap();
        a.daemon.answer_with("bridges.register", refusal);
        fill(&a.dialog, cx, command);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| !d.add.problems.is_empty()).await;
        let problems = flow(&a.dialog, cx, |d, _| d.add.problems.clone());
        assert_eq!(problems, [Field::Name, Field::Program, Field::Arg(1)]);
        assert_eq!(flow(&a.dialog, cx, |d, _| d.add.step), Step::Form);
        // Editing a field takes its problem away.
        cx.update(|window, cx| {
            let name = a.dialog.read(cx).name.clone();
            name.update(cx, |n, cx| n.focus(window, cx));
        });
        cx.simulate_input("!");
        cx.run_until_parked();
        let problems = flow(&a.dialog, cx, |d, _| d.add.problems.clone());
        assert_eq!(problems, [Field::Program, Field::Arg(1)]);
    }

    /// QA 46b81c0/02: register refused because of the keyring says so in one line at the top of
    /// the first step, in the app's words for what the keyring did; never under Address. An
    /// `unavailable` with no keyring detail stays "Armageddon couldn't add it".
    #[gpui::test]
    async fn the_keyring_is_said_at_the_top_of_the_first_step(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Url, cx).await;
        fill(&a.dialog, cx, url);
        let cases = [
            (
                "absent",
                "Armageddon can't reach the keyring, so it can't keep the bridge's token",
            ),
            (
                "no_answer",
                "The keyring didn't answer: unlock it, then Continue",
            ),
            ("refused", "The keyring refused to keep the bridge's token"),
            (
                "unreadable",
                "The keyring gave back a token Armageddon can't read",
            ),
            ("failed", "The keyring couldn't keep the bridge's token"),
            ("melted", "The keyring couldn't keep the bridge's token"),
        ];
        for (n, (value, words)) in cases.into_iter().enumerate() {
            let refusal: Response = serde_json::from_value(json!({"id": 0, "error": {
                "code": "unavailable", "message": "the message is never shown",
                "keyring": value}}))
            .unwrap();
            a.daemon.answer_with("bridges.register", refusal);
            click(cx, "add-continue");
            assert!(a.daemon.wait_for("bridges.register", n + 1));
            until(&a.dialog, cx, |d| d.add.keyring.is_some()).await;
            let said = flow(&a.dialog, cx, |d, _| {
                d.add.keyring.as_ref().map(Field::keyring)
            });
            assert_eq!(said, Some(words), "{value}");
            assert_eq!(flow(&a.dialog, cx, |d, _| d.add.step), Step::Form);
            assert!(
                flow(&a.dialog, cx, |d, _| d.add.problems.is_empty()),
                "{value}"
            );
            let line = cx.debug_bounds("add-keyring").expect("the keyring's line");
            let name = cx.debug_bounds("add-name").expect("Name");
            assert!(
                line.bottom() <= name.top(),
                "{value}: {line:?} above {name:?}"
            );
            let words = cx.debug_bounds("field-problem").expect("its words");
            let dialog = cx.debug_bounds("add-dialog").expect("the dialog");
            assert!(
                dialog.left() <= words.left() && words.right() <= dialog.right(),
                "{value}: {words:?} inside {dialog:?}"
            );
        }

        // Without the detail: the daemon stopping, as before, under the form.
        let stopping: Response = serde_json::from_value(json!({"id": 0, "error": {
            "code": "unavailable", "message": "stopping"}}))
        .unwrap();
        a.daemon.answer_with("bridges.register", stopping);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| !d.add.problems.is_empty()).await;
        assert_eq!(
            flow(&a.dialog, cx, |d, _| d.add.problems.clone()),
            [Field::Form]
        );
        assert_eq!(flow(&a.dialog, cx, |d, _| d.add.keyring.clone()), None);
        assert!(cx.debug_bounds("add-keyring").is_none());
    }

    /// QA's NOTE on c8e71eb: an argument typed into its field, with no Space or Enter, goes
    /// with Continue as the others do.
    #[gpui::test]
    async fn an_argument_still_being_typed_goes_with_continue(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, |f| {
            command(f);
            f.args = vec!["--scenario".into()];
        });
        click(cx, "add-arg");
        cx.simulate_input("splunk");
        cx.run_until_parked();
        click(cx, "add-continue");
        assert!(a.daemon.wait_for("bridges.register", 1));
        let sent = sent(&a.daemon, "bridges.register");
        assert_eq!(sent[0]["mode"]["args"], json!(["--scenario", "splunk"]));
    }

    /// The argument still being typed is checked as the others: refused, it is said on its
    /// chip.
    #[gpui::test]
    async fn an_argument_still_being_typed_is_checked_as_the_others(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        let refusal: Response = serde_json::from_value(json!({"id": 0, "error": {
            "code": "invalid_params", "message": "not UTF-8", "path": "mode.args[1]"}}))
        .unwrap();
        a.daemon.answer_with("bridges.register", refusal);
        fill(&a.dialog, cx, |f| {
            command(f);
            f.args = vec!["--scenario".into()];
        });
        click(cx, "add-arg");
        cx.simulate_input("splunk");
        cx.run_until_parked();
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| !d.add.problems.is_empty()).await;
        assert_eq!(
            flow(&a.dialog, cx, |d, _| d.add.problems.clone()),
            [Field::Arg(1)]
        );
        assert_eq!(
            flow(&a.dialog, cx, |d, _| d.add.fields().args.clone()),
            ["--scenario", "splunk"]
        );
        assert!(cx.debug_bounds("add-arg-1").is_some(), "a chip of its own");
    }

    /// QA b567722/05: a long argument's chip stays in the dialog, its text cut and its × whole;
    /// the whole argument shows on hover.
    #[gpui::test]
    async fn a_long_arguments_chip_stays_in_the_dialog(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        let long = format!("--base={}", "a".repeat(292));
        fill(&a.dialog, cx, |f| {
            command(f);
            f.args = vec!["--site".into(), long.clone()];
        });
        // The dialog's opening is over.
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        let dialog = cx.debug_bounds("add-dialog").expect("the dialog");
        let chip = cx.debug_bounds("add-arg-1").expect("the long chip");
        let remove = cx.debug_bounds("add-arg-remove-1").expect("its ×");
        assert!(
            dialog.left() <= chip.left() && chip.right() <= dialog.right(),
            "{chip:?} in {dialog:?}"
        );
        assert!(
            dialog.left() <= remove.left() && remove.right() <= dialog.right(),
            "× {remove:?} in {dialog:?}"
        );
        assert!(remove.size.width >= px(12.), "the × whole: {remove:?}");
        assert!(remove.right() <= chip.right(), "the × in its chip");
        assert_eq!(chip.size.height, px(24.), "one line");
        // Its text is cut, on one line, before the ×.
        let words = cx.debug_bounds("add-arg-text-1").expect("its text");
        assert!(words.size.height <= px(16.), "one line: {words:?}");
        assert!(
            words.right() <= remove.left(),
            "{words:?} before {remove:?}"
        );

        cx.simulate_mouse_move(chip.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.simulate_mouse_move(
            chip.center() + gpui::point(px(1.), px(0.)),
            None,
            gpui::Modifiers::none(),
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let tip = cx
            .debug_bounds("add-arg-tip-1")
            .expect("the whole argument on hover");
        assert!(
            tip.size.height > chip.size.height && tip.size.width <= px(ui::TIP_MEASURE),
            "the whole of it: {tip:?}"
        );
    }

    /// QA 453b516/02, its steps: with the keyring's line and the form's problem standing, each
    /// change through the dialog takes both away, not typing alone.
    #[gpui::test]
    async fn every_change_in_the_dialog_clears_the_keyrings_line(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, |f| {
            command(f);
            f.env = ["CONFLUENCE_USER", "CONFLUENCE_TOKEN", "CONFLUENCE_SPACE"]
                .map(|name| EnvRow {
                    name: name.into(),
                    ..EnvRow::default()
                })
                .into();
        });
        let refused = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                a.dialog.update(cx, |d, cx| {
                    d.add.keyring = Some(KeyringFailure::Refused);
                    d.add.problems = vec![Field::Form];
                    cx.notify();
                })
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("add-keyring").is_some());
        };
        let cleared = |cx: &mut VisualTestContext, what: &str| {
            cx.run_until_parked();
            assert!(cx.debug_bounds("add-keyring").is_none(), "{what}");
            let problems = flow(&a.dialog, cx, |d, _| d.add.problems.clone());
            assert!(!problems.contains(&Field::Form), "{what}: {problems:?}");
        };
        refused(cx);
        cx.update(|window, cx| {
            let program = a.dialog.read(cx).program.clone();
            program.update(cx, |p, cx| p.focus(window, cx));
        });
        cx.simulate_input("x");
        cleared(cx, "typing in Program");
        refused(cx);
        click(cx, "add-arg");
        cx.simulate_input("--verbose ");
        cleared(cx, "a chip added");
        refused(cx);
        click(cx, "add-arg-remove-0");
        cleared(cx, "× on a chip");
        refused(cx);
        click(cx, "add-env-lock-1");
        cleared(cx, "the lock");
        refused(cx);
        click(cx, "add-variable");
        cleared(cx, "Add variable");
        refused(cx);
        click(cx, "add-env-remove-0");
        cleared(cx, "an env row's −");
        refused(cx);
        // Mode's last segment is URL.
        let mode = cx.debug_bounds("add-mode").expect("Mode");
        let url = gpui::point(mode.right() - px(16.), mode.center().y);
        cx.simulate_click(url, gpui::Modifiers::none());
        assert_eq!(flow(&a.dialog, cx, |d, _| d.add.fields().kind), Kind::Url);
        cleared(cx, "URL in Mode");
    }

    /// Hovers chip `ix` until its bubble shows: the bubble's text's bounds.
    fn hover_chip(cx: &mut VisualTestContext, ix: usize) -> gpui::Bounds<gpui::Pixels> {
        let selector: &'static str = format!("add-arg-{ix}").leak();
        let chip = cx.debug_bounds(selector).expect("the chip");
        cx.simulate_mouse_move(chip.center(), None, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.simulate_mouse_move(
            chip.center() + gpui::point(px(1.), px(0.)),
            None,
            gpui::Modifiers::none(),
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let tip: &'static str = format!("add-arg-tip-{ix}").leak();
        cx.debug_bounds(tip).expect("the argument's bubble")
    }

    /// QA 453b516/03: at Settings' least size, a 200-character argument's bubble wraps at its
    /// measure and stays in the window, its end drawn; a short one is one line.
    #[gpui::test]
    async fn a_long_arguments_bubble_wraps_inside_the_window(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        cx.simulate_resize(gpui::size(px(1024.), px(760.)));
        // Hyphens, where gpui's own wrap would break and leave lines short.
        let long: String = format!("--cql={}", "order=lastmodified-desc;".repeat(9))
            .chars()
            .take(200)
            .collect();
        fill(&a.dialog, cx, |f| {
            command(f);
            f.args = vec!["--site".into(), long.clone()];
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        let window = cx.update(|window, _| window.viewport_size());
        let tip = hover_chip(cx, 1);
        assert!(tip.size.width <= px(ui::TIP_MEASURE), "{tip:?}");
        assert!(
            tip.left() >= px(0.) && tip.right() <= window.width,
            "{tip:?} in {window:?}"
        );
        assert!(
            tip.top() >= px(0.) && tip.bottom() <= window.height,
            "{tip:?} in {window:?}"
        );
        let per_line = cx.update(|window, _| ui::tip_line(window));
        let lines = long.chars().count().div_ceil(per_line);
        assert!(lines > 1, "{per_line}");
        assert_eq!(tip.size.height, px(16.) * lines as f32, "filled: {tip:?}");
        // Each line but the last is full: gpui's wrap would break after a hyphen.
        for n in 0..lines - 1 {
            let selector: &'static str = format!("add-arg-tip-1-{n}").leak();
            let line = cx.debug_bounds(selector).expect("a line of its own");
            let full = px(7.2) * per_line as f32;
            assert!((line.size.width - full).abs() <= px(1.), "{n}: {line:?}");
        }

        // A short one: one line.
        cx.simulate_mouse_move(gpui::point(px(5.), px(5.)), None, gpui::Modifiers::none());
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        let tip = hover_chip(cx, 0);
        assert_eq!(tip.size.height, px(16.), "one line: {tip:?}");
    }

    /// QA's stray bubble (453b516, seen once): a chip's bubble showing, × on that chip, the
    /// pointer still: the removed argument's bubble doesn't stay. A guard: it doesn't reproduce
    /// here, before or after this item.
    #[gpui::test]
    async fn a_removed_chips_bubble_goes_with_it(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, |f| {
            command(f);
            f.args = vec!["--".into(), "--site".into(), "acme.atlassian.net".into()];
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        hover_chip(cx, 0);
        let remove = cx.debug_bounds("add-arg-remove-0").expect("its ×");
        cx.simulate_mouse_move(remove.center(), None, gpui::Modifiers::none());
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("add-arg-tip-0").is_some(),
            "the bubble shows over its ×"
        );
        cx.simulate_click(remove.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            flow(&a.dialog, cx, |d, _| d.add.fields().args.clone()),
            ["--site", "acme.atlassian.net"]
        );
        for _ in 0..3 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(300));
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("add-arg-tip-0").is_none(),
                "no bubble stays"
            );
        }
    }

    /// Two equal arguments are two chips: hovering the second shows its own bubble under it
    /// (one id for both shows none), and its × removes one of them.
    #[gpui::test]
    async fn equal_arguments_are_chips_of_their_own(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, |f| {
            command(f);
            f.args = vec!["-v".into(), "-v".into()];
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        let second = cx.debug_bounds("add-arg-1").expect("the second chip");
        let tip = hover_chip(cx, 1);
        assert!(
            cx.debug_bounds("add-arg-tip-0").is_none(),
            "the first chip's bubble"
        );
        assert!(tip.top() >= second.bottom(), "{tip:?} under {second:?}");
        let remove = cx.debug_bounds("add-arg-remove-1").expect("its ×");
        cx.simulate_click(remove.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            flow(&a.dialog, cx, |d, _| d.add.fields().args.clone()),
            ["-v"]
        );
    }

    /// QA 9362966/01: Name (sans) and Program (mono) show what they hold, alternates off.
    #[gpui::test]
    async fn its_fields_show_what_they_hold(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        let (name, program) = a
            .dialog
            .read_with(cx, |d, _| (d.name.clone(), d.program.clone()));
        for (what, input, face) in [
            ("name", &name, crate::assets::SANS),
            ("program", &program, crate::assets::MONO),
        ] {
            let (family, calt) = ui::tests::face_of(input).expect(what);
            assert_eq!(family.as_ref(), face, "{what}");
            assert_eq!(calt, Some(false), "{what}: drawn with its alternates on");
        }
    }

    /// QA 9362966/02: × on a chip clicked as the pointer arrives, before its bubble's delay:
    /// once the delay passes, the removed argument's bubble doesn't show over the chip that
    /// took its place. A bubble there is that chip's own (acme.atlassian.net, one line of 18).
    #[gpui::test]
    async fn a_removed_chips_pending_bubble_goes_with_it(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, |f| {
            command(f);
            f.args = vec!["--site".into(), "acme.atlassian.net".into()];
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        let remove = cx.debug_bounds("add-arg-remove-0").expect("its ×");
        cx.simulate_mouse_move(remove.center(), None, gpui::Modifiers::none());
        cx.simulate_click(remove.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            flow(&a.dialog, cx, |d, _| d.add.fields().args.clone()),
            ["acme.atlassian.net"]
        );
        for _ in 0..4 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(300));
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            if let Some(line) = cx.debug_bounds("add-arg-tip-0-0") {
                let own = px(7.2) * 18.;
                assert!(
                    (line.size.width - own).abs() <= px(1.),
                    "the removed chip's bubble: {line:?}"
                );
            }
        }
    }

    /// The daemon goes while the form is open: Continue is disabled and nothing is sent.
    #[gpui::test]
    async fn offline_in_the_middle_registers_nothing(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, command);
        let Adding {
            daemon,
            store,
            dialog,
            ..
        } = a;
        drop(daemon);
        until(&store, cx, |s| !s.client().live()).await;
        assert_eq!(
            flow(&dialog, cx, |d, cx| d.continue_state(cx)),
            ButtonState::Disabled
        );
        click(cx, "add-continue");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(flow(&dialog, cx, |d, _| d.add.registered().cloned()), None);
        assert_eq!(flow(&dialog, cx, |d, _| d.add.step), Step::Form);
        assert!(has_dialog(cx));
    }

    /// Register's answer is lost with the connection; the daemon finishes it after the
    /// reconnect. The flow sends it again under the same id, is told it's taken, and waits:
    /// the bridge that shows is what it sent, so it is this flow's. One bridge, and step 2.
    #[gpui::test]
    async fn a_lost_register_finished_later_is_one_bridge(cx: &mut TestAppContext) {
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, command);
        a.daemon.silence("bridges.register");
        click(cx, "add-continue");
        assert!(a.daemon.wait_for("bridges.register", 1));
        let conflict: Response = serde_json::from_value(json!({"id": 0, "error": {
            "code": "conflict", "message": "the id is taken"}}))
        .unwrap();
        a.daemon.answer_with("bridges.register", conflict);
        a.daemon.hang_up();
        until(&a.store, cx, |s| !s.client().live()).await;
        until(&a.store, cx, |s| s.client().live()).await;
        until(&a.dialog, cx, |d| d.add.waiting_until().is_some()).await;
        let registers = sent(&a.daemon, "bridges.register");
        assert_eq!(registers.len(), 2);
        assert!(registers.iter().all(|r| r["id"] == "confluence-2"));
        assert_eq!(
            flow(&a.dialog, cx, |d, _| d.add.step),
            Step::Form,
            "it waits"
        );

        let starting = json!({"state": "starting", "since": "2026-12-15T11:24:00Z"});
        push(
            &a.daemon,
            413,
            confluence_2(command_mode(), starting, false),
        );
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        assert_eq!(
            sent(&a.daemon, "bridges.register").len(),
            2,
            "never a third"
        );
        let confluences = a.store.read_with(cx, |s, _| {
            s.bridges()
                .iter()
                .filter(|b| b.name == "Confluence")
                .count()
        });
        assert_eq!(confluences, 2, "the one there before, and this one");
        assert_eq!(
            flow(&a.dialog, cx, |d, _| d.add.registered().cloned()),
            Some(id("confluence-2"))
        );
    }

    #[gpui::test]
    async fn secret_paste_in_a_locked_variable_is_exact(cx: &mut TestAppContext) {
        use crate::settings_window::secret_input::paste_tests::*;
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, |f| {
            command(f);
            f.env = vec![EnvRow {
                name: "TEST_VALUE".into(),
                ..EnvRow::default()
            }];
        });
        click(cx, "add-env-lock-0");
        let value = flow(&a.dialog, cx, |d, _| d.env[0].value.clone());
        let expected = sample();
        paste(&value, &expected, cx);
        let marker = format!("Δ{}", std::process::id());
        assert!(!flow(&a.dialog, cx, |d, _| format!("{:?}", d.add)
            .contains(&marker)));
        cannot_copy(cx);
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        let calls = sent(&a.daemon, "bridges.register");
        assert_eq!(calls.len(), 1);
        let var = &calls[0]["mode"]["env"][0];
        assert!(var["secret"] == true);
        assert!(var["value"].as_str() == Some(expected.as_str()));
        click(cx, "add-back");
        no_history(&value, cx);
    }

    #[gpui::test]
    async fn secret_paste_is_forgotten_at_unlock_and_cancel(cx: &mut TestAppContext) {
        use crate::settings_window::secret_input::paste_tests::*;
        let (a, cx) = adding(Kind::Command, cx).await;
        fill(&a.dialog, cx, |f| {
            command(f);
            f.env = vec![EnvRow {
                name: "TEST_VALUE".into(),
                secret: true,
                ..EnvRow::default()
            }];
        });
        let value = flow(&a.dialog, cx, |d, _| d.env[0].value.clone());
        paste(&value, &sample(), cx);
        click(cx, "add-env-lock-0");
        no_history(&value, cx);
        click(cx, "add-env-lock-0");
        paste(&value, &sample(), cx);
        cx.update(|w, cx| a.dialog.update(cx, |d, cx| d.cancel(w, cx)));
        cx.run_until_parked();
        assert!(value.read_with(cx, |i, _| i.value().is_empty()));
        assert!(flow(&a.dialog, cx, |d, _| d
            .add
            .fields()
            .env
            .iter()
            .all(|r| r.value.is_empty())));
        assert!(sent(&a.daemon, "bridges.register").is_empty());
    }

    /// A secret goes to the daemon once, in register; once answered, what was typed is gone,
    /// from the flow and its field, and an update after leaves it as the daemon keeps it. It is
    /// in no Debug and never in the cache.
    #[gpui::test]
    async fn a_typed_secret_goes_once_and_is_dropped_once_answered(cx: &mut TestAppContext) {
        const TYPED: &str = "typed-SECRET-4f9e";
        let (a, cx) = adding(Kind::Command, cx).await;
        let cache = a.dir.path().join("cache").join(crate::api::cache::FILE);
        fill(&a.dialog, cx, |f| {
            command(f);
            f.env = vec![EnvRow {
                name: "CONFLUENCE_TOKEN".into(),
                value: TYPED.to_owned().into(),
                secret: true,
                kept: false,
            }];
        });
        assert!(
            !format!("{:?}", flow(&a.dialog, cx, |d, _| format!("{:?}", d.add))).contains(TYPED)
        );
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| d.add.step == Step::Connect).await;
        let registered = sent(&a.daemon, "bridges.register");
        assert_eq!(registered[0]["mode"]["env"][0]["value"], TYPED);

        let row = flow(&a.dialog, cx, |d, cx| {
            (
                d.add.fields().env[0].clone(),
                d.env[0].value.read(cx).value().to_string(),
            )
        });
        assert!(
            row.0.value.is_empty() && row.0.kept,
            "dropped once answered"
        );
        assert_eq!(row.1, "", "and gone from its field");

        click(cx, "add-back");
        fill(&a.dialog, cx, |f| {
            f.program = "/opt/confluence-bridge".into()
        });
        click(cx, "add-continue");
        until(&a.dialog, cx, |d| {
            d.add.step == Step::Connect && !d.add.busy()
        })
        .await;
        let updated = sent(&a.daemon, "bridges.update");
        assert_eq!(
            updated[0]["mode"]["env"][0]["value"],
            Value::Null,
            "kept, not sent again"
        );
        assert_eq!(updated[0]["mode"]["env"][0]["secret"], true);
        let everything = format!("{:?}", a.daemon.received());
        assert_eq!(everything.matches(TYPED).count(), 1, "sent once");

        cx.executor().advance_clock(crate::api::store::CACHE_EVERY);
        cx.run_until_parked();
        let cached = std::fs::read_to_string(&cache).unwrap();
        assert!(!cached.contains(TYPED));
    }

    #[test]
    fn a_level_word_is_split_off_only_when_it_is_the_lines_level() {
        let line = |level: Option<LogLevel>, text: &str| BridgeLine {
            seq: 1,
            at: "2026-12-15T11:24:00Z".parse().unwrap(),
            level,
            text: text.into(),
            cut: false,
        };
        let e = line(
            Some(LogLevel::Error),
            "error: CONFLUENCE_BASE_URL is not set",
        );
        assert_eq!(
            level_split(&e),
            (Some("error:"), " CONFLUENCE_BASE_URL is not set")
        );
        let w = line(Some(LogLevel::Warn), "WARNING retrying");
        assert_eq!(level_split(&w), (Some("WARNING"), " retrying"));
        let t = line(Some(LogLevel::Error), "2026-12-15T11:24:00Z ERROR x");
        assert_eq!(level_split(&t), (None, "2026-12-15T11:24:00Z ERROR x"));
        let n = line(None, "error: x");
        assert_eq!(level_split(&n), (None, "error: x"));
    }

    #[test]
    fn every_frame_reads_back_and_draws_its_own_bridge() {
        for words in [
            "1",
            "1-url",
            "2",
            "3",
            "3-url",
            "3-waiting",
            "3-waiting-url",
            "3-error",
            "1-keyring-absent",
            "1-keyring-no_answer",
            "1-keyring-refused",
            "1-keyring-unreadable",
            "1-keyring-failed",
            "1-long-arg",
        ] {
            let frame = AddFrame::from_words(words).unwrap();
            let has_bridge = matches!(
                frame,
                AddFrame::Waiting(_) | AddFrame::Connected(_) | AddFrame::Failed
            );
            assert_eq!(frame.bridge().is_some(), has_bridge, "{words}");
        }
        assert_eq!(AddFrame::from_words("4"), None);
        assert_eq!(AddFrame::from_words("1-keyring-melted"), None);
    }

    #[gpui::test]
    async fn add_bridge_opens_for_custom_bridges_and_hides_native_bridges(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let _daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;

        let (view, cx) = rooted(Page::Bridges, cx);
        let dialog = cx.update(|window, cx| view.update(cx, |v, cx| v.open_add(window, cx)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("add-kind-command").is_some());
        assert!(cx.debug_bounds("add-name").is_none());
        click(cx, "add-kind-url");
        click(cx, "add-continue");
        assert_eq!(flow(&dialog, cx, |d, _| d.add.fields().kind), Kind::Url);
        click(cx, "add-back");
        click(cx, "add-kind-command");
        click(cx, "add-continue");

        assert_eq!(flow(&dialog, cx, |d, _| d.add.fields().kind), Kind::Command);
        assert!(cx.debug_bounds("add-program").is_some());
        for builtin in BuiltinBridge::ALL {
            let selector: &'static str = format!("add-builtin-{}", builtin.as_str()).leak();
            assert!(
                cx.debug_bounds(selector).is_none(),
                "native bridge {} must not be listed in Add bridge",
                builtin.as_str()
            );
        }
    }
}
