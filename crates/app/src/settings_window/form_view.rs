//! A bridge's Settings on its page (frames `bridge-settings`, `bridge-settings-full`): the form
//! its schema makes ([`SettingsForm`]), its bars, Save and Revert, and the secrets.
//!
//! One lives for each bridge while the window is open, so edits outlive leaving the page and are
//! dropped with the window (I5: they are the window's alone until Save). What is typed into a
//! secret is read once, at Save, into the call, and the field is emptied as the call goes.

use super::secret_input::SecretField;
use std::collections::HashMap;

use armageddon_proto::ids::Revision;
use armageddon_proto::local_api::bridges::{BridgeStatus, RestartBridge, Settings};
use armageddon_proto::local_api::{ApiErrorCode, Bridge, Mode};
use armageddon_proto::settings::{Secret, SettingsSchema};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, anchored, deferred, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::bridge_pages::{group, group_row};
use crate::api::client::CallError;
use crate::api::store::{self, Store};
use crate::bridges::form::{Draft, FieldKind, SecretEdit, SettingsForm};
use crate::bridges::words;
use crate::theme::States;
use crate::ui::{
    self, ButtonHeight, ButtonKind, ButtonState, Choice, ChoiceAt, FieldLook, StyledExt as _, icon,
    text,
};

/// The width of a field's control column, as the mock's `.fc`.
const CONTROL: f32 = 300.;

/// A form state the command line sets, for a frame's picture (`--form`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormFrame {
    /// Frame `bridge-settings`: Base URL was saved and needs a restart, and the request budget
    /// has the bridge's problem.
    RestartProblem,
    /// Frame `bridge-settings-full`: the same budget, and the settings changed elsewhere.
    Changed,
}

impl FormFrame {
    pub const WORDS: &str = "restart-problem or changed";

    pub fn from_words(words: &str) -> Option<Self> {
        match words {
            "restart-problem" => Some(Self::RestartProblem),
            "changed" => Some(Self::Changed),
            _ => None,
        }
    }
}

/// How long a form the bridge didn't answer for waits before it asks again.
const RETRY: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether a bridge in `status` answers calls, so its settings can be read.
fn answers(status: &BridgeStatus) -> bool {
    match status {
        BridgeStatus::Ok { .. }
        | BridgeStatus::Degraded { .. }
        | BridgeStatus::NeedsSettings { .. }
        | BridgeStatus::Error { .. } => true,
        BridgeStatus::Starting { .. }
        | BridgeStatus::Stopped { .. }
        | BridgeStatus::Unreachable { .. }
        | BridgeStatus::Exited { .. }
        | BridgeStatus::Blocked { .. }
        | BridgeStatus::Removing { .. } => false,
    }
}

/// Where the form's settings are.
enum Load {
    /// Asked for, not answered yet.
    Waiting,
    /// They can't be read now; why, in the app's words.
    Unreadable(String),
    Ready,
}

/// Something new went to the top of the form: Save's or Restart's error, or a problem the form
/// can't place. The page shows it if it is scrolled past (QA 86b5b95/04).
pub struct ToTop;

impl gpui::EventEmitter<ToTop> for FormView {}

/// Something the page brings into view if it is out of it, by where it was last drawn (in the
/// window).
pub enum Reveal {
    /// ⌘S found a reason Save can't save, out of the JSON: the place that says it goes 16
    /// under the bar (QA 34fbb34/03).
    Problem(gpui::Pixels),
    /// A Save started with Save out of view: Save comes in, 16 under the bar from above or
    /// 16 over the window's bottom from below, where its spinner and then its answer show.
    Save(gpui::Bounds<gpui::Pixels>),
}

impl gpui::EventEmitter<Reveal> for FormView {}

/// A place the page can be brought to: a field's row, the line under Edit as JSON, or Save.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Mark {
    Field(usize),
    Json,
    Save,
}

/// Where each mark was last drawn, in the window.
type Tops = std::rc::Rc<std::cell::RefCell<HashMap<Mark, gpui::Bounds<gpui::Pixels>>>>;

/// A marker over its parent that keeps the parent's bounds as `mark`'s, each frame it is
/// drawn. It paints nothing and takes no events.
fn marker(tops: &Tops, mark: Mark) -> impl IntoElement {
    let tops = tops.clone();
    gpui::canvas(
        move |bounds, _, _| {
            tops.borrow_mut().insert(mark, bounds);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

pub struct FormView {
    bridge: Bridge,
    load: Load,
    form: Option<SettingsForm>,
    /// The bridges topic's settings revision when the form was built or last saved.
    seen: Option<Revision>,
    /// Text, URL and number fields, by field.
    texts: HashMap<usize, Entity<InputState>>,
    /// Multi-line and raw fields.
    areas: HashMap<usize, Entity<TextareaState>>,
    /// A list's items.
    items: HashMap<usize, Vec<Entity<InputState>>>,
    /// A secret being replaced: what is typed.
    secrets: HashMap<usize, SecretField>,
    /// The other controls' focus, by name.
    focus: HashMap<String, FocusHandle>,
    /// The dropdown whose menu is open.
    open: Option<usize>,
    saving: bool,
    /// Why the last Save didn't save.
    failure: Option<String>,
    /// The last Save needs a restart: the fields it changed, by title.
    restart: Option<Vec<String>>,
    /// The daemon has said the bridge needs its restart since that Save: once it no longer
    /// does, the process started again and the bar goes.
    restart_seen_required: bool,
    /// The settings changed elsewhere while edited here.
    elsewhere: bool,
    /// A form state to set once the form is built (`--form`).
    frame: Option<FormFrame>,
    /// Focus the first empty field that needs a value once the form is built.
    first_empty: bool,
    /// Edit as JSON's text, while it is open, and what follows its changes.
    json: Option<(Entity<TextareaState>, Subscription)>,
    /// Where the rows and the JSON's line were last drawn.
    tops: Tops,
    _inputs: Vec<Subscription>,
    _task: Option<Task<()>>,
    /// A read of the settings is in flight. It always ends: the daemon bounds its call to the
    /// bridge (10 s, SPEC §17.3), and the client ends every pending call on a disconnect.
    asking: bool,
    /// The next read of a form the bridge didn't answer for, [`RETRY`] after it: set only after
    /// a failed answer, or once the daemon answers again after a read that timed out. Setting it
    /// replaces the one before, so there is one tick at a time and never two reads (QA 34da21f/02,
    /// e420403/01). It asks through `ask_again`, which does nothing once the form is read or
    /// while a read is in flight; leaving the answering states drops it, and so does the view,
    /// dropped.
    retry: Option<Task<()>>,
    /// Whether `retry` is set and hasn't fired.
    tick_pending: bool,
    /// The last read that reached the daemon timed out (QA e420403/01). The daemon was hung,
    /// and the client closed the connection; the read is still in that connection's socket,
    /// and a resumed daemon runs it. Until a read is answered, the reads the app starts by
    /// itself wait for a tick 30 s after the daemon answers again, longer than the 12 s the
    /// daemon gives that stale read (SPEC §17.3), so the bridge never gets two at once.
    timed_out: bool,
    /// Whether the connection was live when the store last changed.
    live: bool,
    _store: Option<Subscription>,
}

impl FormView {
    pub fn new(
        bridge: Bridge,
        frame: Option<FormFrame>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            bridge,
            load: Load::Waiting,
            form: None,
            seen: None,
            texts: HashMap::new(),
            areas: HashMap::new(),
            items: HashMap::new(),
            secrets: HashMap::new(),
            focus: HashMap::new(),
            open: None,
            saving: false,
            failure: None,
            restart: None,
            restart_seen_required: false,
            elsewhere: false,
            frame,
            first_empty: false,
            json: None,
            tops: Tops::default(),
            _inputs: Vec::new(),
            _task: None,
            asking: false,
            retry: None,
            tick_pending: false,
            timed_out: false,
            live: false,
            _store: None,
        };
        // Known from the cache before the daemon answers: the settings are asked for again
        // once it does, while there is no form.
        if let Some(store) = Store::global(cx) {
            this.live = store.read(cx).client().live();
            this._store = Some(cx.observe_in(&store, window, |this, store, window, cx| {
                let live = store.read(cx).client().live();
                let came = live && !this.live;
                this.live = live;
                if came && this.form.is_none() {
                    if this.timed_out {
                        this.arm(window, cx);
                    } else {
                        this.reload(window, cx);
                    }
                }
            }));
        }
        this.reload(window, cx);
        this
    }

    /// The form, once it is built.
    pub fn form(&self) -> Option<&SettingsForm> {
        self.form.as_ref()
    }

    /// Tests: the daemon has answered for the settings, with them or with why not.
    #[cfg(test)]
    pub fn answered(&self) -> bool {
        !matches!(self.load, Load::Waiting)
    }

    /// The input of field `ix`, if it takes text on one line.
    pub fn text_of(&self, ix: usize) -> Option<&Entity<InputState>> {
        self.texts.get(&ix)
    }

    /// Whether the bridge has settings to show: its hello says so.
    pub fn has_settings(bridge: &Bridge) -> bool {
        bridge.hello.as_ref().is_some_and(|h| h.has_settings)
    }

    /// Asks for the settings again, and builds the form from them: what was edited goes.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            self.load = Load::Unreadable(words::settings_unreadable(&self.bridge.name, false));
            return;
        };
        let answer = store.update(cx, |store, _| store.get_settings(&self.bridge.id));
        // Asked again, a form that couldn't be read keeps its line until the answer comes.
        if self.form.is_none() && !matches!(self.load, Load::Unreadable(_)) {
            self.load = Load::Waiting;
        }
        let seen = self.bridge.settings_revision.clone();
        self.asking = true;
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                this.asking = false;
                match answer {
                    Ok(settings) => {
                        this.timed_out = false;
                        this.build(settings, seen, window, cx);
                    }
                    Err(CallError::Timeout) => {
                        this.timed_out = true;
                        this.load =
                            Load::Unreadable(words::settings_unreadable(&this.bridge.name, true));
                        // The client closed the connection with it: the tick is armed once the
                        // daemon answers again.
                    }
                    Err(e) => {
                        let running = !matches!(e, CallError::Offline);
                        if running {
                            this.timed_out = false;
                        }
                        this.load = Load::Unreadable(words::settings_unreadable(
                            &this.bridge.name,
                            running,
                        ));
                        // The bridge didn't answer, though its state says it does: asked again
                        // in a while, as a short outage keeps its state (the daemon's reconnect
                        // covers an offline one).
                        if running && answers(&this.bridge.status) {
                            this.arm(window, cx);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Sets the tick: [`RETRY`] from now, in place of any tick set before, so there is one.
    fn arm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tick_pending = true;
        self.retry = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(RETRY).await;
            this.update_in(cx, |this, window, cx| this.tick(window, cx))
                .ok();
        }));
    }

    /// The tick: asks again. Offline, after a read that timed out, it sends nothing (the call
    /// fails at once), and the daemon answering again arms the next.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tick_pending = false;
        self.ask_again(window, cx);
    }

    /// A form that couldn't be read asks again: once, while no read is in flight, and keeping
    /// its line meanwhile, so one that fails again shows no flicker. A form read is left alone,
    /// its values and edits with it (QA 1b10f83/02).
    pub fn ask_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.load, Load::Unreadable(_)) && !self.asking {
            self.reload(window, cx);
        }
    }

    fn build(
        &mut self,
        settings: Settings,
        seen: Option<Revision>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let schema = settings
            .schema
            .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));
        let form = SettingsForm::new(
            &SettingsSchema::read(&schema),
            &settings.settings,
            &self.bridge.name,
        );
        self.form = Some(form);
        self.seen = seen;
        self.load = Load::Ready;
        self.elsewhere = false;
        self.failure = None;
        self.open = None;
        self.make_inputs(window, cx);
        if let Some(frame) = self.frame.take() {
            self.set_frame(frame, window, cx);
        }
        if std::mem::take(&mut self.first_empty) {
            self.focus_first_empty(window, cx);
        }
    }

    /// Focuses the first field that needs a value and has none: its input, a list's Add, or a
    /// secret's field to type it into. Once the form is built, if it isn't yet.
    pub fn focus_first_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.form else {
            self.first_empty = true;
            return;
        };
        let empty = form.fields().iter().position(|f| {
            f.required
                && match &f.draft {
                    Draft::Text(t) => t.is_empty(),
                    Draft::List(items) => items.is_empty(),
                    Draft::Chosen(chosen) => chosen.is_empty(),
                    Draft::Secret { set, edit } => {
                        *edit == SecretEdit::Clear || (!*set && *edit == SecretEdit::Keep)
                    }
                    Draft::Bool(_) => false,
                }
        });
        let Some(ix) = empty else {
            return;
        };
        let draft = form.fields()[ix].draft.clone();
        match draft {
            Draft::Secret { .. } => {
                if let Some(form) = &mut self.form {
                    form.secret(ix, SecretEdit::Replace);
                }
                let input = self.secret_input(ix, window, cx);
                input.update(cx, |input, cx| input.focus(window, cx));
            }
            Draft::List(_) => self.add_item(ix, window, cx),
            Draft::Chosen(_) => {
                let focus = self.focus_of(format!("check-{ix}-0"), cx);
                focus.focus(window, cx);
            }
            _ => {
                if let Some(input) = self.texts.get(&ix) {
                    input.update(cx, |input, cx| input.focus(window, cx));
                } else if let Some(area) = self.areas.get(&ix) {
                    area.update(cx, |area, cx| area.focus(window, cx));
                } else {
                    let focus = self.focus_of(format!("select-{ix}"), cx);
                    focus.focus(window, cx);
                }
            }
        }
        cx.notify();
    }

    /// Sets `frame` now if the form is built, else once it is.
    pub fn ask_frame(&mut self, frame: FormFrame, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_some() {
            self.set_frame(frame, window, cx);
            cx.notify();
        } else {
            self.frame = Some(frame);
        }
    }

    /// The command line's form state (`--form`), for a frame's picture.
    fn set_frame(&mut self, frame: FormFrame, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        let Some(budget) = form.find("advanced.request_budget_per_min") else {
            return;
        };
        form.edit(budget, Draft::Text("600".into()));
        form.place(&[(
            "advanced.request_budget_per_min".into(),
            "This GitLab allows at most 300 per minute".into(),
        )]);
        if let Some(input) = self.texts.get(&budget) {
            input.update(cx, |input, cx| input.set_value("600", window, cx));
        }
        match frame {
            FormFrame::RestartProblem => self.restart = Some(vec!["Base URL".into()]),
            FormFrame::Changed => {
                self.elsewhere = true;
                if self.json.is_none() {
                    self.toggle_json(window, cx);
                }
            }
        }
    }

    /// One input for each field that takes text, filled from the form.
    fn make_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.texts.clear();
        self.areas.clear();
        self.items.clear();
        self.forget_secrets(window, cx);
        self.secrets.clear();
        self._inputs.clear();
        let Some(form) = &self.form else {
            return;
        };
        let fields: Vec<(usize, FieldKind, Draft, Option<String>, bool)> = form
            .fields()
            .iter()
            .enumerate()
            .map(|(ix, f)| {
                (
                    ix,
                    f.kind.clone(),
                    f.draft.clone(),
                    f.placeholder.clone(),
                    f.read_only,
                )
            })
            .collect();
        for (ix, kind, draft, placeholder, read_only) in fields {
            match (kind, draft) {
                (FieldKind::Multiline | FieldKind::Raw, Draft::Text(value)) => {
                    let area = cx.new(|cx| {
                        let mut state = TextareaState::new(window, cx)
                            .auto_grow(1, 12)
                            .placeholder(placeholder.unwrap_or_default());
                        state.set_value(value, window, cx);
                        state.set_disabled(read_only, cx);
                        state
                    });
                    let sub =
                        cx.subscribe_in(&area, window, move |this, area, e: &InputEvent, _, cx| {
                            if matches!(e, InputEvent::Change) {
                                let value = area.read(cx).value().to_string();
                                this.edit(ix, Draft::Text(value), cx);
                            }
                        });
                    self._inputs.push(sub);
                    self.areas.insert(ix, area);
                }
                (_, Draft::Text(value)) => {
                    let input =
                        self.text_input(&value, placeholder.as_deref(), read_only, window, cx);
                    let sub = cx.subscribe_in(
                        &input,
                        window,
                        move |this, input, e: &InputEvent, _, cx| {
                            if matches!(e, InputEvent::Change) {
                                let value = input.read(cx).value().to_string();
                                this.edit(ix, Draft::Text(value), cx);
                            }
                        },
                    );
                    self._inputs.push(sub);
                    self.texts.insert(ix, input);
                }
                (_, Draft::List(items)) => {
                    let inputs = items
                        .iter()
                        .enumerate()
                        .map(|(item, value)| {
                            self.item_input(ix, item, value, read_only, window, cx)
                        })
                        .collect();
                    self.items.insert(ix, inputs);
                }
                _ => {}
            }
        }
    }

    fn text_input(
        &mut self,
        value: &str,
        placeholder: Option<&str>,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let (value, placeholder) = (value.to_owned(), placeholder.unwrap_or_default().to_owned());
        cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(placeholder);
            state.set_value(value, window, cx);
            state.set_disabled(disabled, cx);
            state
        })
    }

    /// Secret `ix`'s field for Replace…, masked: the form learns whether it has text as it
    /// changes, never the text.
    fn secret_input(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SecretField {
        let input = SecretField::new("", "New value", true, window, cx);
        let sub = cx.subscribe_in(&input, window, move |this, input, e: &InputEvent, _, cx| {
            if matches!(e, InputEvent::Change) {
                let typed = !input.read(cx).value().is_empty();
                if let Some(form) = &mut this.form {
                    form.secret_typed(ix, typed);
                }
                cx.notify();
            }
        });
        self._inputs.push(sub);
        self.secrets.insert(ix, input.clone());
        if let Some(form) = &mut self.form {
            form.secret_typed(ix, false);
        }
        input
    }

    /// Empties every secret's field: what was typed is gone, and the form knows.
    fn forget_secrets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (ix, input) in &self.secrets {
            input.clear(window, cx);
            if let Some(form) = &mut self.form {
                form.secret_typed(*ix, false);
            }
        }
    }

    /// A list's item `item`: its edits set that item.
    fn item_input(
        &mut self,
        ix: usize,
        item: usize,
        value: &str,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let input = self.text_input(value, None, disabled, window, cx);
        let sub = cx.subscribe_in(&input, window, move |this, input, e: &InputEvent, _, cx| {
            if matches!(e, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                if let Some(form) = &mut this.form {
                    // The item's place now: one removed before it moved it.
                    let at = this
                        .items
                        .get(&ix)
                        .and_then(|inputs| inputs.iter().position(|i| i == input))
                        .unwrap_or(item);
                    form.set_item(ix, at, value);
                    this.failure = None;
                    cx.notify();
                }
            }
        });
        self._inputs.push(sub);
        input
    }

    fn edit(&mut self, ix: usize, draft: Draft, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.form {
            if form.fields().get(ix).is_some_and(|f| f.draft == draft) {
                return;
            }
            form.edit(ix, draft);
            self.failure = None;
            cx.notify();
        }
    }

    /// The bridges topic changed the bridge: a newer settings revision reloads a form with no
    /// edits, and shows "Changed elsewhere" over one with edits. A form that couldn't be read
    /// is asked for again once the bridge has said hello, or turns to a state that answers.
    pub fn bridge_changed(&mut self, bridge: &Bridge, window: &mut Window, cx: &mut Context<Self>) {
        let hello_came =
            bridge.hello.as_ref().map(|h| h.at) != self.bridge.hello.as_ref().map(|h| h.at);
        let came_back = answers(&bridge.status) && !answers(&self.bridge.status);
        if !answers(&bridge.status) {
            self.retry = None;
            self.tick_pending = false;
        }
        self.bridge = bridge.clone();
        if self.restart.is_some()
            && matches!(bridge.mode, Mode::Command(_))
            && !bridge.restart_required
        {
            // The process started again since: the new settings are used.
            if self.restart_seen_required {
                self.restart = None;
                self.restart_seen_required = false;
            }
        }
        if bridge.restart_required {
            self.restart_seen_required = true;
        }
        match self.load {
            // After a read that timed out, the tick asks: one is armed, or set here.
            Load::Unreadable(_) if (hello_came || came_back) && self.timed_out => {
                if !self.tick_pending {
                    self.arm(window, cx);
                }
                return;
            }
            Load::Unreadable(_) if hello_came || came_back => return self.ask_again(window, cx),
            Load::Ready => {}
            _ => return,
        }
        if self.saving || bridge.settings_revision == self.seen {
            return;
        }
        let Some(form) = &self.form else {
            return;
        };
        if bridge.settings_revision.as_ref() == Some(form.base()) {
            self.seen = bridge.settings_revision.clone();
            return;
        }
        if form.is_changed() {
            self.elsewhere = true;
            cx.notify();
        } else {
            self.reload(window, cx);
        }
    }

    /// Save: checks, then `bridges.settings_put` with what was typed into the secrets, which
    /// are emptied as it goes.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || store::acting("settings-save", cx) != ButtonState::Ready {
            return;
        }
        let Some(form) = &mut self.form else {
            return;
        };
        if !form.is_changed() {
            return;
        }
        if !form.try_save() {
            // The reason into view: a refused field's row, else the JSON's line. From the JSON,
            // its line under the cursor is the reason in view, and nothing moves.
            let in_json = self.json.as_ref().is_some_and(|(area, _)| {
                use gpui::Focusable as _;
                area.focus_handle(cx).is_focused(window)
            });
            let mark = match form.first_problem() {
                Some((ix, _)) => Some(Mark::Field(ix)),
                None => form.json_error().map(|_| Mark::Json),
            };
            let top = mark.and_then(|mark| self.tops.borrow().get(&mark).map(|b| b.top()));
            if let (false, Some(top)) = (in_json, top) {
                cx.emit(Reveal::Problem(top));
            }
            cx.notify();
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let secrets = &self.secrets;
        let put = form.put(|ix| secrets.get(&ix).map(|input| Secret::new(input.exact(cx))));
        // What the form keeps of the call: the values, and which secrets it named.
        let mut kept = put.clone();
        for secret in kept.secrets.values_mut() {
            *secret = secret.as_ref().map(|_| Secret::new(""));
        }
        let changed = form.changed_titles();
        let answer = store.update(cx, |store, _| store.put_settings(&self.bridge.id, put));
        self.forget_secrets(window, cx);
        self.saving = true;
        self.failure = None;
        let save = self.tops.borrow().get(&Mark::Save).copied();
        if let Some(save) = save {
            cx.emit(Reveal::Save(save));
        }
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                this.saving = false;
                this.saved(answer, &kept, changed, window, cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn saved(
        &mut self,
        answer: Result<armageddon_proto::settings::SettingsPutReply, CallError>,
        kept: &armageddon_proto::settings::SettingsPut,
        changed: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = &mut self.form else {
            return;
        };
        match answer {
            Ok(reply) => {
                form.saved(kept, reply.revision.clone());
                self.seen = Some(reply.revision);
                self.elsewhere = false;
                if reply.restart_required {
                    self.restart = Some(changed);
                    self.restart_seen_required = false;
                }
                self.make_inputs(window, cx);
            }
            Err(CallError::Api(e)) if e.code == ApiErrorCode::InvalidSettings => {
                let problems: Vec<(String, String)> = e
                    .details
                    .problems
                    .iter()
                    .map(|p| (p.path.clone(), p.message.clone()))
                    .collect();
                form.place(&problems);
            }
            Err(CallError::Api(e)) if e.code == ApiErrorCode::Conflict => self.elsewhere = true,
            Err(e) => self.failure = Some(words::save_error(&e, &self.bridge.name)),
        }
        let topped = self.failure.is_some()
            || self.elsewhere
            || self
                .form
                .as_ref()
                .is_some_and(|f| !f.top_problems().is_empty());
        if topped {
            cx.emit(ToTop);
        }
        // A secret being replaced is typed again: what was typed is gone.
        self.forget_secrets(window, cx);
    }

    pub fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        form.revert();
        let text = form.json_text();
        self.failure = None;
        self.make_inputs(window, cx);
        // Edit as JSON goes back too, as folding it shut and open does: left as typed, its next
        // keystroke would make the edit taken back the draft again (QA 34fbb34/02).
        if let Some((area, _)) = &self.json {
            area.clone()
                .update(cx, |a, cx| a.set_value(text, window, cx));
        }
        cx.notify();
    }

    fn restart_bridge(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        let answer = store.update(cx, |store, _| {
            store.call(&RestartBridge {
                id: self.bridge.id.clone(),
            })
        });
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                match answer {
                    Ok(_) => this.restart = None,
                    Err(e) => {
                        this.failure = Some(crate::api::words::call_error(&e).to_owned());
                        cx.emit(ToTop);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens or shuts Edit as JSON: open, it shows the form as JSON, secrets masked.
    fn toggle_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.json.take().is_some() {
            if let Some(form) = &mut self.form {
                form.close_json();
            }
            cx.notify();
            return;
        }
        let Some(form) = &self.form else {
            return;
        };
        let text = form.json_text();
        let area = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).auto_grow(1, 400);
            state.set_value(text.clone(), window, cx);
            state
        });
        let sub = cx.subscribe_in(&area, window, |this, area, e: &InputEvent, window, cx| {
            if !matches!(e, InputEvent::Change) {
                return;
            }
            let text = area.read(cx).value().to_string();
            if let Some(form) = &mut this.form {
                form.edit_json(&text);
                this.failure = None;
                this.sync_inputs(window, cx);
                cx.notify();
            }
        });
        self.json = Some((area, sub));
        cx.notify();
    }

    /// Each field's input shows its draft, after Edit as JSON changed them.
    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.form else {
            return;
        };
        let drafts: Vec<(usize, Draft)> = form
            .fields()
            .iter()
            .enumerate()
            .map(|(ix, f)| (ix, f.draft.clone()))
            .collect();
        let mut remake = false;
        for (ix, draft) in drafts {
            match draft {
                Draft::Text(value) => {
                    let input = self.texts.get(&ix).cloned();
                    if let Some(input) = input
                        && input.read(cx).value() != value.as_str()
                    {
                        input.update(cx, |i, cx| i.set_value(value.clone(), window, cx));
                    }
                    let area = self.areas.get(&ix).cloned();
                    if let Some(area) = area
                        && area.read(cx).value() != value.as_str()
                    {
                        area.update(cx, |a, cx| a.set_value(value.clone(), window, cx));
                    }
                }
                Draft::List(items) => {
                    let shown: Vec<String> = self
                        .items
                        .get(&ix)
                        .map(|inputs| {
                            inputs
                                .iter()
                                .map(|i| i.read(cx).value().to_string())
                                .collect()
                        })
                        .unwrap_or_default();
                    remake |= shown != items;
                }
                _ => {}
            }
        }
        if remake {
            // A list's items changed: the inputs are made again.
            self.make_inputs(window, cx);
        }
    }

    /// Edit as JSON, 32 below what is above it: shut, its disclosure; open, the form as JSON,
    /// coloured, and why it doesn't read if it doesn't.
    pub fn json_part(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.form.as_ref()?;
        let (text, error) = (form.json_text(), form.json_error().map(str::to_owned));
        // Under the JSON: why it doesn't read, else the first value the form refuses, named by
        // its key as an unknown key is (QA 34fbb34/03).
        let line = error
            .clone()
            .or_else(|| form.first_problem().map(|(_, words)| words));
        let focus = self.focus_of("json".into(), cx);
        let entity = cx.entity();
        let disclosure = ui::disclosure(
            "settings-json",
            "Edit as JSON",
            self.json.is_some(),
            &focus,
            move |window, cx| entity.update(cx, |this, cx| this.toggle_json(window, cx)),
            window,
            cx,
        );
        let mut part = v_flex().mt(px(32.)).gap(px(8.)).child(
            div()
                .debug_selector(|| "settings-json".into())
                .child(disclosure),
        );
        if let Some(area) = self.json.as_ref().map(|(area, _)| area.clone()) {
            use gpui::Focusable as _;
            // What the form changed shows here unless the JSON is being typed into.
            if !area.focus_handle(cx).is_focused(window)
                && error.is_none()
                && area.read(cx).value() != text.as_str()
            {
                area.update(cx, |a, cx| a.set_value(text.clone(), window, cx));
            }
            let shown = area.read(cx).value().to_string();
            let colours = json_colours(&shown, cx);
            area.update(cx, |a, cx| a.set_decorations(colours, cx));
            let code = States::current(cx).code_background.0;
            let element = Textarea::new(&area)
                .appearance(false)
                .px_0()
                .py_0()
                .text_size(px(12.))
                .line_height(px(20.))
                .mono();
            part = part
                .child(
                    div()
                        .debug_selector(|| "settings-json-text".into())
                        .rounded(px(8.))
                        .bg(code)
                        // The mock's 12 by 16 padding, less what the textarea keeps of its
                        // own: 8 above, 8 below and 10 at its left.
                        .pl(px(6.))
                        .pr(px(16.))
                        .pt(px(4.))
                        .pb(px(4.))
                        .child(element),
                )
                .children(line.map(|words| {
                    div()
                        .relative()
                        .debug_selector(|| "settings-json-problem".into())
                        .child(marker(&self.tops, Mark::Json))
                        .child(ui::field_problem(words, cx))
                }));
        }
        Some(part.into_any_element())
    }

    fn focus_of(&mut self, name: String, cx: &mut Context<Self>) -> FocusHandle {
        self.focus
            .entry(name)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    // ---- Drawing ---------------------------------------------------------------------------

    /// The Settings part: the bars, what the form can't place, the groups and the Save row; or
    /// why it can't show.
    pub fn settings_part(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        match &self.load {
            Load::Waiting => return div().h(px(44.)).into_any_element(),
            Load::Unreadable(why) => {
                return group(cx)
                    .child(group_row(true, cx).child(text(13., 400, muted, why.clone())))
                    .into_any_element();
            }
            Load::Ready => {}
        }
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        // Save's and Restart's errors, then the problems the form can't place: at the top, where
        // the person looks after ⌘S (DESIGN, Save's other errors).
        let top: Vec<String> = self
            .failure
            .iter()
            .cloned()
            .chain(form.top_problems().iter().cloned())
            .collect();
        let sections: Vec<(Option<String>, Vec<usize>)> = form
            .sections()
            .iter()
            .map(|s| (s.title.clone(), s.fields.clone()))
            .collect();
        let bars = self.bars(cx);
        let mut column = v_flex().children(bars);
        if !top.is_empty() {
            column = column.child(
                v_flex()
                    .gap(px(4.))
                    .mb(px(16.))
                    .children(top.into_iter().map(|p| ui::field_problem(p, cx))),
            );
        }
        for (ix, (title, fields)) in sections.into_iter().enumerate() {
            // An untitled section after a group (a root field placed after it by x-order) is
            // set apart by the same 24 a title's section has, and nothing more.
            let apart = ix > 0 && title.is_none();
            let label = title.map(|t| {
                div()
                    .when(ix > 0, |s| s.mt(px(24.)))
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .mb(px(8.))
                    .child(t)
            });
            let rows: Vec<AnyElement> = fields
                .iter()
                .enumerate()
                .map(|(n, &field)| self.row(field, n == 0, window, cx))
                .collect();
            column = column.children(label).child(
                group(cx)
                    .when(apart, |s| s.mt(px(24.)))
                    .debug_selector(move || format!("settings-group-{ix}"))
                    .children(rows),
            );
        }
        column.child(self.save_row(cx)).into_any_element()
    }

    /// "Changed elsewhere" (with Reload), then "Restart required" (with Restart, for a command
    /// bridge), 24 above the form.
    fn bars(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut bars = Vec::new();
        if self.elsewhere {
            let reload = ui::button(
                "settings-reload",
                "Reload",
                ButtonKind::Secondary,
                ButtonHeight::Small,
                store::acting("settings-reload", cx),
                cx,
            )
            .debug_selector(|| "settings-reload".into())
            .on_click(cx.listener(|this, _, window, cx| {
                this.elsewhere = false;
                this.reload(window, cx);
            }));
            bars.push(
                ui::notice_banner(
                    "info",
                    "Changed elsewhere",
                    "these settings changed while you were editing them",
                    Some(reload.into_any_element()),
                    cx,
                )
                .debug_selector(|| "settings-elsewhere".into())
                .into_any_element(),
            );
        }
        let command = matches!(self.bridge.mode, Mode::Command(_));
        let restart = match (&self.restart, command && self.bridge.restart_required) {
            (Some(changed), _) => Some(changed.clone()),
            (None, true) => Some(Vec::new()),
            (None, false) => None,
        };
        if let Some(changed) = restart {
            let line = words::restart_line(&self.bridge.name, command, &changed);
            let button = command.then(|| {
                ui::button(
                    "settings-restart",
                    "Restart",
                    ButtonKind::Secondary,
                    ButtonHeight::Small,
                    store::acting("settings-restart", cx),
                    cx,
                )
                .debug_selector(|| "settings-restart".into())
                .on_click(cx.listener(|this, _, _, cx| this.restart_bridge(cx)))
                .into_any_element()
            });
            bars.push(
                ui::notice_banner("rotate-cw", "Restart required", line, button, cx)
                    .debug_selector(|| "settings-restart-bar".into())
                    .into_any_element(),
            );
        }
        let n = bars.len();
        bars.into_iter()
            .enumerate()
            .map(|(ix, bar)| {
                div()
                    .mb(px(if ix + 1 == n { 24. } else { 8. }))
                    .child(bar)
                    .into_any_element()
            })
            .collect()
    }

    /// A field's row: its title (and description) at the left, its control in the 300 px
    /// column at the right (a switch or a secret's buttons at the end), and its problems under
    /// the control.
    fn row(
        &mut self,
        ix: usize,
        first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let Some(field) = form.fields().get(ix).cloned() else {
            return div().into_any_element();
        };
        let problems = form.problems(ix);
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let label = v_flex()
            .debug_selector(move || format!("settings-label-{ix}"))
            .flex_1()
            .min_w_0()
            .pt(px(4.))
            .child(text(13., 400, fg, field.title.clone()))
            .children(
                field
                    .description
                    .clone()
                    .map(|d| text(12., 400, muted, d).mt(px(2.))),
            );
        let field_problems: Vec<AnyElement> = problems
            .iter()
            .filter(|p| p.item.is_none())
            .map(|p| ui::field_problem(p.message.clone(), cx).into_any_element())
            .collect();
        let problem = !problems.is_empty();
        let disabled = field.read_only;
        let look = FieldLook {
            focused: false,
            problem,
            disabled,
        };
        let (control, auto) = match (&field.kind, &field.draft) {
            (FieldKind::Switch, Draft::Bool(on)) => {
                (self.switch(ix, *on, disabled, window, cx), true)
            }
            (FieldKind::Secret, Draft::Secret { set, edit }) => {
                let replacing = *edit == SecretEdit::Replace;
                (
                    self.secret(ix, *set, *edit, problem, window, cx),
                    !replacing,
                )
            }
            (FieldKind::Dropdown(choices), Draft::Text(value)) => {
                let shown = choices
                    .iter()
                    .find(|c| c.value == *value)
                    .map(|c| SharedString::from(c.label.clone()));
                (
                    self.select(ix, shown, choices.clone(), look, window, cx),
                    false,
                )
            }
            (FieldKind::Checks(choices), Draft::Chosen(chosen)) => (
                self.checks(ix, choices.clone(), chosen.clone(), disabled, window, cx),
                false,
            ),
            (FieldKind::List { singular }, Draft::List(_)) => {
                let label = match singular {
                    Some(one) => format!("Add {one}"),
                    None => "Add".to_owned(),
                };
                (self.list(ix, label, &problems, disabled, window, cx), false)
            }
            (FieldKind::Multiline | FieldKind::Raw, _) => match self.areas.get(&ix) {
                Some(area) => (area_field(area, look, window, cx), false),
                None => (div().into_any_element(), false),
            },
            (FieldKind::Integer(_) | FieldKind::Number(_), _) => match self.texts.get(&ix) {
                Some(input) => {
                    let input =
                        ui::text_field(input, false, look, None, None, window, cx).w(px(96.));
                    let unit = field.unit.clone().map(|u| text(13., 400, muted, u));
                    (
                        h_flex()
                            .gap(px(8.))
                            .child(input)
                            .children(unit)
                            .into_any_element(),
                        false,
                    )
                }
                None => (div().into_any_element(), false),
            },
            _ => match self.texts.get(&ix) {
                Some(input) => (
                    ui::text_field(input, false, look, None, None, window, cx).into_any_element(),
                    false,
                ),
                None => (div().into_any_element(), false),
            },
        };
        let control = if auto {
            // A switch or a secret's buttons at the row's end, its problems under them.
            let at_end = h_flex().flex_none().pt(px(2.)).justify_end().child(control);
            if field_problems.is_empty() {
                at_end.into_any_element()
            } else {
                v_flex()
                    .flex_none()
                    .gap(px(8.))
                    .items_end()
                    .child(at_end)
                    .children(field_problems)
                    .into_any_element()
            }
        } else {
            // Leave a third of the row for the label and gap on narrow pages.
            // The field and its problems share the same column.
            v_flex()
                .w(px(CONTROL))
                .max_w(gpui::relative(2. / 3.))
                .flex_none()
                .gap(px(8.))
                .child(control)
                .children(field_problems)
                .into_any_element()
        };
        let name = field.name();
        group_row(first, cx)
            .items_start()
            .debug_selector(move || format!("settings-field-{name}"))
            .child(marker(&self.tops, Mark::Field(ix)))
            .child(label)
            .child(control)
            .into_any_element()
    }

    fn switch(
        &mut self,
        ix: usize,
        on: bool,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus = self.focus_of(format!("switch-{ix}"), cx);
        let entity = cx.entity();
        let at = ChoiceAt {
            on,
            choice: if disabled {
                Choice::Disabled
            } else {
                Choice::Ready
            },
            focus: &focus,
            surface: States::current(cx).surface.0,
        };
        ui::switch(
            ("settings-switch", ix),
            at,
            Box::new(move |_, cx| {
                entity.update(cx, |this, cx| this.edit(ix, Draft::Bool(!on), cx))
            }),
            window,
            cx,
        )
    }

    fn checks(
        &mut self,
        ix: usize,
        choices: Vec<armageddon_proto::settings::Choice>,
        chosen: Vec<String>,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fg = cx.theme().foreground;
        let surface = States::current(cx).surface.0;
        let mut row = h_flex().flex_wrap().gap_x(px(16.)).gap_y(px(8.)).pt(px(4.));
        for (n, choice) in choices.into_iter().enumerate() {
            let focus = self.focus_of(format!("check-{ix}-{n}"), cx);
            let entity = cx.entity();
            let value = choice.value.clone();
            let at = ChoiceAt {
                on: chosen.contains(&choice.value),
                choice: if disabled {
                    Choice::Disabled
                } else {
                    Choice::Ready
                },
                focus: &focus,
                surface,
            };
            let check = ui::checkbox(
                SharedString::from(format!("settings-check-{ix}-{n}")),
                at,
                Box::new(move |_, cx| {
                    entity.update(cx, |this, cx| {
                        if let Some(form) = &mut this.form {
                            form.toggle(ix, &value);
                            this.failure = None;
                            cx.notify();
                        }
                    })
                }),
                window,
                cx,
            );
            row = row.child(
                h_flex()
                    .gap(px(8.))
                    .whitespace_nowrap()
                    .child(check)
                    .child(text(13., 400, fg, choice.label)),
            );
        }
        row.into_any_element()
    }

    fn select(
        &mut self,
        ix: usize,
        shown: Option<SharedString>,
        choices: Vec<armageddon_proto::settings::Choice>,
        look: FieldLook,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus = self.focus_of(format!("select-{ix}"), cx);
        let open = self.open == Some(ix);
        let focused = focus.is_focused(window) || open;
        let mut body = ui::select_box(shown, "Choose", FieldLook { focused, ..look }, cx)
            .id(("settings-select", ix))
            .debug_selector(move || format!("settings-select-{ix}"));
        if !look.disabled {
            body = body
                .track_focus(&focus)
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open = if this.open == Some(ix) {
                        None
                    } else {
                        Some(ix)
                    };
                    cx.notify();
                }));
        }
        let menu = open.then(|| {
            let theme = cx.theme();
            let rows = choices.into_iter().enumerate().map(|(n, choice)| {
                let value = choice.value.clone();
                let current = self
                    .form
                    .as_ref()
                    .and_then(|f| f.fields().get(ix))
                    .is_some_and(|f| f.draft == Draft::Text(value.clone()));
                h_flex()
                    .id(("settings-option", ix * 1000 + n))
                    .debug_selector(move || format!("settings-option-{ix}-{n}"))
                    .h(px(28.))
                    .px(px(8.))
                    .gap(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.accent))
                    .child(text(13., 400, theme.popover_foreground, choice.label).flex_1())
                    .when(current, |s| {
                        s.child(icon("check", 14, theme.popover_foreground))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open = None;
                        this.edit(ix, Draft::Text(value.clone()), cx);
                        cx.notify();
                    }))
            });
            deferred(
                anchored().snap_to_window().child(
                    v_flex()
                        .id(("settings-menu", ix))
                        .occlude()
                        .mt(px(4.))
                        .w(px(CONTROL))
                        .p(px(4.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow_md()
                        .children(rows)
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.open = None;
                            cx.notify();
                        })),
                ),
            )
            .with_priority(1)
        });
        v_flex().child(body).children(menu).into_any_element()
    }

    fn list(
        &mut self,
        ix: usize,
        add_label: String,
        problems: &[crate::bridges::form::Problem],
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let inputs = self.items.get(&ix).cloned().unwrap_or_default();
        let mut column = v_flex().gap(px(4.));
        for (item, input) in inputs.iter().enumerate() {
            let problem: Vec<String> = problems
                .iter()
                .filter(|p| p.item == Some(item))
                .map(|p| p.message.clone())
                .collect();
            let look = FieldLook {
                focused: false,
                problem: !problem.is_empty(),
                disabled,
            };
            let remove = (!disabled).then(|| {
                let focus = self.focus_of(format!("remove-{ix}-{item}"), cx);
                let surface = ui::field_fill(cx);
                ui::icon_button_sized(
                    SharedString::from(format!("settings-remove-{ix}-{item}")),
                    "x",
                    ui::IconSize::InField,
                    &focus,
                    surface,
                    window,
                    cx,
                )
                .tooltip(|window, cx| {
                    gpui_component::tooltip::Tooltip::new("Remove").build(window, cx)
                })
                .on_click(
                    cx.listener(move |this, _, window, cx| this.remove_item(ix, item, window, cx)),
                )
                .into_any_element()
            });
            column = column.child(
                ui::text_field(input, false, look, None, remove, window, cx)
                    .pr(px(3.))
                    .debug_selector(move || format!("settings-item-{ix}-{item}")),
            );
            column = column.children(problem.into_iter().map(|p| ui::field_problem(p, cx)));
        }
        let focus = self.focus_of(format!("add-{ix}"), cx);
        let entity = cx.entity();
        let add = ui::add_link(
            SharedString::from(format!("settings-add-{ix}")),
            add_label,
            &focus,
            disabled,
            move |window, cx| entity.update(cx, |this, cx| this.add_item(ix, window, cx)),
            window,
            cx,
        );
        v_flex()
            .gap(px(8.))
            .child(column)
            .child(div().child(add))
            .into_any_element()
    }

    fn add_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        form.add_item(ix);
        self.failure = None;
        let item = self.items.get(&ix).map_or(0, Vec::len);
        let input = self.item_input(ix, item, "", false, window, cx);
        input.update(cx, |input, cx| input.focus(window, cx));
        self.items.entry(ix).or_default().push(input);
        cx.notify();
    }

    fn remove_item(&mut self, ix: usize, item: usize, _: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        form.remove_item(ix, item);
        self.failure = None;
        if let Some(inputs) = self.items.get_mut(&ix)
            && item < inputs.len()
        {
            inputs.remove(item);
        }
        cx.notify();
    }

    /// A secret's row: "Set" with `lock`, or "Not set" with `lock-open`, then Replace… and
    /// Clear; while replaced, the masked field it is typed into, and Cancel.
    fn secret(
        &mut self,
        ix: usize,
        set: bool,
        edit: SecretEdit,
        problem: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let ready = store::acting("settings-secret", cx);
        if edit == SecretEdit::Replace {
            let input = match self.secrets.get(&ix) {
                Some(input) => input.clone(),
                None => self.secret_input(ix, window, cx),
            };
            let focus = self.focus_of(format!("secret-cancel-{ix}"), cx);
            let cancel = ui::icon_button_sized(
                SharedString::from(format!("settings-secret-cancel-{ix}")),
                "x",
                ui::IconSize::InField,
                &focus,
                ui::field_fill(cx),
                window,
                cx,
            )
            .tooltip(|window, cx| {
                gpui_component::tooltip::Tooltip::new("Keep the one set").build(window, cx)
            })
            .debug_selector(move || format!("settings-secret-cancel-{ix}"))
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(input) = this.secrets.remove(&ix) {
                    input.clear(window, cx);
                }
                if let Some(form) = &mut this.form {
                    form.secret(ix, SecretEdit::Keep);
                }
                cx.notify();
            }));
            let look = FieldLook {
                focused: false,
                problem,
                disabled: false,
            };
            return input
                .field(ui::text_field(
                    &input,
                    true,
                    look,
                    None,
                    Some(cancel.into_any_element()),
                    window,
                    cx,
                ))
                .pr(px(3.))
                .debug_selector(move || format!("settings-secret-{ix}"))
                .into_any_element();
        }
        let shown_set = set && edit == SecretEdit::Keep;
        let (glyph, words) = if shown_set {
            ("lock", "Set")
        } else {
            ("lock-open", "Not set")
        };
        let button = |id: &'static str, label: &'static str, state: ButtonState, cx: &App| {
            ui::button(
                SharedString::from(format!("{id}-{ix}")),
                label,
                ButtonKind::Secondary,
                ButtonHeight::Small,
                state,
                cx,
            )
            .debug_selector(move || format!("{id}-{ix}"))
        };
        let clear_state = if shown_set {
            ready
        } else {
            ButtonState::Disabled
        };
        let replace = button("settings-replace", "Replace…", ready, cx).on_click(cx.listener(
            move |this, _, window, cx| {
                if let Some(form) = &mut this.form {
                    form.secret(ix, SecretEdit::Replace);
                }
                let input = this.secret_input(ix, window, cx);
                input.update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
            },
        ));
        let clear = button("settings-clear", "Clear", clear_state, cx).on_click(cx.listener(
            move |this, _, _, cx| {
                if let Some(form) = &mut this.form {
                    form.secret(ix, SecretEdit::Clear);
                }
                cx.notify();
            },
        ));
        h_flex()
            .h(px(28.))
            .gap(px(8.))
            .debug_selector(move || format!("settings-secret-{ix}"))
            .child(
                h_flex()
                    .gap(px(6.))
                    .mr(px(4.))
                    .child(icon(glyph, 14, muted))
                    .child(text(13., 400, muted, words)),
            )
            .child(replace)
            .child(clear)
            .into_any_element()
    }

    /// Why Save didn't save, then Revert and Save, 16 under the form.
    fn save_row(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let changed = form.is_changed();
        let can_save = form.can_save();
        let acting = store::acting("settings-save", cx);
        let save_state = match (self.saving, acting, can_save) {
            (true, _, _) => ButtonState::Busy,
            (false, ButtonState::Ready, true) => ButtonState::Ready,
            _ => ButtonState::Disabled,
        };
        // A broken Edit as JSON is taken back too: its text is apart from the values (QA
        // e545fec's note). Text that reads is in the values, so `changed` says the rest.
        let apart = changed || form.json_error().is_some();
        let revert_state = if apart && !self.saving {
            acting
        } else {
            ButtonState::Disabled
        };
        h_flex()
            .relative()
            .mt(px(16.))
            .gap(px(8.))
            .child(marker(&self.tops, Mark::Save))
            .child(div().flex_1().min_w_0())
            .child(
                div().debug_selector(|| "settings-revert".into()).child(
                    ui::button(
                        "settings-revert",
                        "Revert",
                        ButtonKind::Secondary,
                        ButtonHeight::Regular,
                        revert_state,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.revert(window, cx))),
                ),
            )
            .child(
                div().debug_selector(|| "settings-save".into()).child(
                    ui::button(
                        "settings-save",
                        "Save",
                        ButtonKind::Primary,
                        ButtonHeight::Regular,
                        save_state,
                        cx,
                    )
                    .tooltip(if cfg!(target_os = "macos") {
                        "⌘S"
                    } else {
                        "Ctrl+S"
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                ),
            )
            .into_any_element()
    }
}

/// What colours a piece of JSON: the mock's `.json` classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    /// An object's key (`.k`, the syntax's type colour).
    Key,
    /// A string value (`.s`).
    String,
    /// A number, true, false or null (`.n`).
    Number,
    /// `{}[],:` (`.p`).
    Punct,
}

/// `text`'s JSON tokens, as byte ranges: what doesn't read as JSON is left out, so it shows in
/// the text's own colour.
fn json_tokens(text: &str) -> Vec<(std::ops::Range<usize>, Token)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        match bytes[at] {
            b'"' => {
                at += 1;
                while at < bytes.len() && bytes[at] != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
                at = (at + 1).min(bytes.len());
                let next = bytes[at..].iter().find(|b| !b.is_ascii_whitespace());
                let token = if next == Some(&b':') {
                    Token::Key
                } else {
                    Token::String
                };
                out.push((start..at, token));
            }
            b'{' | b'}' | b'[' | b']' | b',' | b':' => {
                at += 1;
                out.push((start..at, Token::Punct));
            }
            b'-' | b'0'..=b'9' => {
                while at < bytes.len()
                    && matches!(bytes[at], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                {
                    at += 1;
                }
                out.push((start..at, Token::Number));
            }
            b if b.is_ascii_alphabetic() => {
                while at < bytes.len() && bytes[at].is_ascii_alphabetic() {
                    at += 1;
                }
                if matches!(text.get(start..at), Some("true" | "false" | "null")) {
                    out.push((start..at, Token::Number));
                }
            }
            _ => at += 1,
        }
    }
    out
}

/// `text`'s colours from the theme's syntax: keys in its type colour, as the mock's `.json`.
fn json_colours(text: &str, cx: &App) -> Vec<gpui_component::input::TextDecoration> {
    let syntax = &cx.theme().highlight_theme;
    let style = |name: &str| syntax.style(name).unwrap_or_default();
    let (key, string, number, punct) = (
        style("type"),
        style("string"),
        style("number"),
        style("punctuation"),
    );
    json_tokens(text)
        .into_iter()
        .map(|(range, token)| {
            let style = match token {
                Token::Key => key,
                Token::String => string,
                Token::Number => number,
                Token::Punct => punct,
            };
            gpui_component::input::TextDecoration::new(range, style)
        })
        .collect()
}

/// A multi-line field: the mock's `.input.textarea`, 12/20 mono, at least 64 tall.
pub(super) fn area_field(
    area: &Entity<TextareaState>,
    look: FieldLook,
    window: &Window,
    cx: &App,
) -> AnyElement {
    use gpui::Focusable as _;
    let focused = area.focus_handle(cx).is_focused(window);
    let element = Textarea::new(area)
        .appearance(false)
        .disabled(look.disabled)
        .px_0()
        .py_0()
        .text_size(px(12.))
        .line_height(px(20.))
        .mono();
    ui::field_box(
        FieldLook {
            focused: focused || look.focused,
            ..look
        },
        cx,
    )
    .h_auto()
    .min_h(px(64.))
    // Two lines sit 12 from its top, as the mock centres them in its 64. The textarea keeps
    // 12 above its first line and 4 below its last of its own.
    .pt(px(0.))
    .pb(px(6.))
    .child(div().flex_1().min_w_0().mt(px(-1.)).child(element))
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use armageddon_proto::local_api::wire::Response;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use serde_json::{Value, json};

    use super::*;
    use crate::api::fake::FakeDaemon;
    use crate::settings_window::tests::{click, id, live, rooted, until};
    use crate::settings_window::{Page, SettingsWindow};

    /// A secret the tests type: it must reach the call and nothing else.
    const TYPED: &str = "xoxb-TESTONLY-typed-secret";

    struct Open {
        dir: tempfile::TempDir,
        daemon: FakeDaemon,
        store: Entity<Store>,
        view: Entity<SettingsWindow>,
        form: Entity<FormView>,
    }

    /// The app on the fake daemon, Settings at Slack's page, its form built from the example
    /// `bridges.settings_get` (revision r17).
    async fn slack(cx: &mut TestAppContext) -> (Open, &mut VisualTestContext) {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
        let (view, cx) = rooted(Page::Bridge(id("slack")), cx);
        let form = view.read_with(cx, |v, _| v.forms.get(&id("slack")).cloned());
        let form = form.expect("Slack's page made its form");
        until(&form, cx, |f| f.form.is_some()).await;
        cx.run_until_parked();
        let open = Open {
            dir,
            daemon,
            store,
            view,
            form,
        };
        (open, cx)
    }

    fn ix(form: &Entity<FormView>, name: &str, cx: &mut VisualTestContext) -> usize {
        form.read_with(cx, |f, _| f.form.as_ref().and_then(|f| f.find(name)))
            .unwrap_or_else(|| panic!("no field {name}"))
    }

    /// Types `text` at the end of `input`, as a person does.
    fn type_into(input: &Entity<InputState>, text: &str, cx: &mut VisualTestContext) {
        cx.update(|window, cx| input.update(cx, |i, cx| i.focus(window, cx)));
        cx.run_until_parked();
        cx.simulate_input(text);
        cx.run_until_parked();
    }

    fn handle_input(open: &Open, cx: &mut VisualTestContext) -> Entity<InputState> {
        let at = ix(&open.form, "my_handle", cx);
        open.form.read_with(cx, |f, _| f.texts[&at].clone())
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

    fn error(error: Value) -> Response {
        serde_json::from_value(json!({"id": 0, "error": error})).unwrap()
    }

    /// Slack as the bridges topic shows it, at settings revision `revision`.
    fn slack_at(daemon: &FakeDaemon, revision: &str) -> Value {
        let snapshot = daemon
            .goldens()
            .snapshot("bridges")
            .unwrap()
            .snapshot
            .clone();
        let mut slack = snapshot
            .as_array()
            .and_then(|b| b.iter().find(|b| b["id"] == "slack"))
            .cloned()
            .unwrap();
        slack["settings_revision"] = json!(revision);
        slack
    }

    /// Pushes `bridge` on the bridges topic at `seq` (the example snapshot is at 412).
    fn push(daemon: &FakeDaemon, seq: u64, bridge: Value) {
        let line = json!({"topic": "bridges", "seq": seq, "data": {"change": "changed", "bridge": bridge}});
        let mut line = serde_json::to_vec(&line).unwrap();
        line.push(b'\n');
        daemon.send(&line).unwrap();
    }

    fn saved(open: &Open, cx: &mut VisualTestContext) -> bool {
        open.form.read_with(cx, |f, _| !f.saving)
    }

    #[gpui::test]
    async fn narrow_channels_stays_on_one_line_beside_the_list(cx: &mut TestAppContext) {
        let (_open, cx) = slack(cx).await;
        click(cx, "settings-replace-0");
        for (w, h) in [(1440., 900.), (1024., 680.), (720., 600.)] {
            cx.simulate_resize(gpui::size(px(w), px(h)));
            cx.run_until_parked();
            let label = cx.debug_bounds("settings-label-1").unwrap();
            let first = cx.debug_bounds("settings-item-1-0").unwrap();
            let secret = cx.debug_bounds("settings-secret-0").unwrap();
            assert_eq!(first.left(), secret.left());
            assert!(label.right() + px(12.) <= first.left() && first.right() < px(w));
            assert_eq!(
                label.size.height,
                px(4. + ui::line_height(13.)),
                "{label:?}"
            );
            if w >= 1024. {
                assert_eq!(first.size.width, px(CONTROL));
            }
        }
    }

    #[gpui::test]
    async fn narrow_tab_and_save_keep_the_problem_under_its_field(cx: &mut TestAppContext) {
        use gpui::Focusable as _;
        let (open, cx) = slack(cx).await;
        cx.simulate_resize(gpui::size(px(720.), px(600.)));
        cx.run_until_parked();
        click(cx, "settings-replace-0");
        let channel = open.form.read_with(cx, |f, _| f.items[&1][0].clone());
        for _ in 0..3 {
            cx.simulate_keystrokes("tab");
            if cx.update(|w, cx| channel.focus_handle(cx).is_focused(w)) {
                break;
            }
        }
        assert!(cx.update(|w, cx| channel.focus_handle(cx).is_focused(w)));
        cx.simulate_input("2");
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-s"
        } else {
            "ctrl-s"
        });
        cx.run_until_parked();
        assert!(sent(&open.daemon, "bridges.settings_put").is_empty());
        let problem = cx.debug_bounds("field-problem").unwrap();
        let input = cx.debug_bounds("settings-secret-0").unwrap();
        let next = cx.debug_bounds("settings-field-channels").unwrap();
        assert_eq!(problem.left(), input.left());
        assert!(problem.right() <= input.right());
        assert!(input.bottom() < problem.top() && problem.bottom() < next.top());
    }

    #[gpui::test]
    async fn narrow_long_title_and_description_fit_beside_the_input(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        cx.simulate_resize(gpui::size(px(720.), px(600.)));
        let mut fixture: Value = serde_json::from_str(include_str!(
            "../../../../fixtures/local_api/methods/bridges.settings_get.json"
        ))
        .unwrap();
        fixture["response"]["result"]["schema"]["properties"] = json!({
            "account": {"type":"string", "title":"Account used by this bridge for outgoing messages",
            "description":"Use the name people see in the workspace."},
            "channels": {"type":"array", "title":"Channels","items":{"type":"string"}}
        });
        open.daemon.answer_with(
            "bridges.settings_get",
            serde_json::from_value(fixture["response"].take()).unwrap(),
        );
        open.form.update_in(cx, |f, w, cx| f.reload(w, cx));
        until(&open.form, cx, |f| {
            f.form.as_ref().is_some_and(|f| f.find("account").is_some())
        })
        .await;
        cx.run_until_parked();
        let label = cx.debug_bounds("settings-label-0").unwrap();
        let row = cx.debug_bounds("settings-field-account").unwrap();
        let next = cx.debug_bounds("settings-field-channels").unwrap();
        let control = cx.debug_bounds("settings-item-1-0").unwrap();
        assert!(label.size.height > px(4. + ui::line_height(13.) + 2. + ui::line_height(12.)));
        assert!(label.top() >= row.top() && label.bottom() <= row.bottom());
        assert!(label.right() < control.left() && row.bottom() <= next.top());
    }

    /// Replace…, a new secret typed, then taken back with the field's ×: nothing to save.
    #[gpui::test]
    async fn a_replace_taken_back_leaves_nothing_to_save(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        let token = ix(&open.form, "api_token", cx);
        click(
            cx,
            Box::leak(format!("settings-replace-{token}").into_boxed_str()),
        );
        let secret = open.form.read_with(cx, |f, _| f.secrets[&token].clone());
        type_into(&secret, TYPED, cx);
        click(
            cx,
            Box::leak(format!("settings-secret-cancel-{token}").into_boxed_str()),
        );
        let changed = open
            .form
            .read_with(cx, |f, _| f.form.as_ref().map(SettingsForm::is_changed));
        assert_eq!(changed, Some(false), "nothing to save");
    }

    #[gpui::test]
    async fn secret_paste_replaces_with_the_exact_bytes_once(cx: &mut TestAppContext) {
        use crate::settings_window::secret_input::paste_tests::*;
        let (o, cx) = slack(cx).await;
        let token = ix(&o.form, "api_token", cx);
        click(
            cx,
            Box::leak(format!("settings-replace-{token}").into_boxed_str()),
        );
        let input = o.form.read_with(cx, |v, _| v.secrets[&token].clone());
        let value = sample();
        paste(&input, &value, cx);
        cannot_copy(cx);
        click(cx, "settings-save");
        until(&o.form, cx, |f| !f.saving).await;
        let calls = sent(&o.daemon, "bridges.settings_put");
        assert_eq!(calls.len(), 1);
        assert!(calls[0]["put"]["secrets"]["api_token"].as_str() == Some(value.as_str()));
        no_history(&input, cx);
    }

    #[gpui::test]
    async fn secret_paste_cancel_discards_the_value_and_undo(cx: &mut TestAppContext) {
        use crate::settings_window::secret_input::paste_tests::*;
        let (o, cx) = slack(cx).await;
        let token = ix(&o.form, "api_token", cx);
        let replace: &'static str = Box::leak(format!("settings-replace-{token}").into_boxed_str());
        click(cx, replace);
        let input = o.form.read_with(cx, |v, _| v.secrets[&token].clone());
        paste(&input, &sample(), cx);
        click(
            cx,
            Box::leak(format!("settings-secret-cancel-{token}").into_boxed_str()),
        );
        assert!(input.read_with(cx, |i, _| i.value().is_empty()));
        click(cx, replace);
        let fresh = o.form.read_with(cx, |v, _| v.secrets[&token].clone());
        no_history(&fresh, cx);
        assert!(sent(&o.daemon, "bridges.settings_put").is_empty());
    }

    #[gpui::test]
    async fn secret_paste_keyboard_selection_and_edits_preserve_line_endings(
        cx: &mut TestAppContext,
    ) {
        use crate::settings_window::secret_input::paste_tests::*;
        let (o, cx) = slack(cx).await;
        let token = ix(&o.form, "api_token", cx);
        click(
            cx,
            Box::leak(format!("settings-replace-{token}").into_boxed_str()),
        );
        let input = o.form.read_with(cx, |v, _| v.secrets[&token].clone());
        type_into(&input, "éab", cx);
        let value = sample();
        cx.update(|_, cx| {
            input.update(cx, |i, cx| i.set_selected_range(2..3, cx));
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(value.clone()));
        });
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        });
        cx.run_until_parked();
        assert!(input.read_with(cx, |i, _| i.context_menu_capabilities().is_masked()));
        assert!(cx.update(|_, cx| input.exact(cx)) == format!("é{value}b"));
        // Insert Unicode before the breaks, then replace a selection including a CRLF.
        cx.update(|_, cx| input.update(cx, |i, cx| i.set_selected_range(0..0, cx)));
        cx.simulate_input("界");
        cx.run_until_parked();
        let start = "界é".len() + value.find('\r').unwrap();
        cx.update(|_, cx| input.update(cx, |i, cx| i.set_selected_range(start..start + 2, cx)));
        cx.simulate_input(" ");
        cx.run_until_parked();
        paste(&input, "\n\t", cx);
        paste(&input, "  æ", cx);
        let expected = format!("界é{}b", value.replacen("\r\n", " \n\t  æ", 1));
        click(cx, "settings-save");
        until(&o.form, cx, |f| !f.saving).await;
        let calls = sent(&o.daemon, "bridges.settings_put");
        assert_eq!(calls.len(), 1);
        assert!(calls[0]["put"]["secrets"]["api_token"].as_str() == Some(expected.as_str()));
    }

    #[gpui::test]
    async fn secret_paste_refusal_cannot_restore_or_repeat_a_replacement(cx: &mut TestAppContext) {
        use crate::settings_window::secret_input::paste_tests::*;
        let (o, cx) = slack(cx).await;
        let token = ix(&o.form, "api_token", cx);
        click(
            cx,
            Box::leak(format!("settings-replace-{token}").into_boxed_str()),
        );
        let input = o.form.read_with(cx, |v, _| v.secrets[&token].clone());
        let value = sample();
        paste(&input, &value, cx);
        let refused = error(json!({
            "code": "invalid_settings", "message": "refused",
            "problems": [{"path": "api_token", "message": "Not accepted"}]
        }));
        o.daemon.answer_with("bridges.settings_put", refused);
        click(cx, "settings-save");
        until(&o.form, cx, |f| !f.saving).await;
        no_history(&input, cx);
        click(cx, "settings-save");
        cx.run_until_parked();
        assert_eq!(sent(&o.daemon, "bridges.settings_put").len(), 1);
        o.form.read_with(cx, |v, cx| {
            assert!(input.exact(cx).is_empty());
            let form = v.form.as_ref().unwrap();
            assert!(!form.json_text().contains(&value));
        });
    }

    /// Save sends every value, from the revision the form was built from, and the secret typed
    /// into Replace… once: the field is emptied as the call goes, and the secret reaches
    /// neither the form, nor the cache. The answer's restart shows its bar.
    #[gpui::test]
    async fn save_sends_every_value_and_the_typed_secret_once(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        let token = ix(&open.form, "api_token", cx);
        let handle = handle_input(&open, cx);
        type_into(&handle, "-2", cx);
        click(
            cx,
            Box::leak(format!("settings-replace-{token}").into_boxed_str()),
        );
        let secret = open.form.read_with(cx, |f, _| f.secrets[&token].clone());
        type_into(&secret, TYPED, cx);
        click(cx, "settings-save");
        assert!(
            secret.read_with(cx, |s, _| s.value().is_empty()),
            "emptied as the call goes"
        );
        until(&open.form, cx, |f| !f.saving && f.restart.is_some()).await;

        let puts = sent(&open.daemon, "bridges.settings_put");
        assert_eq!(puts.len(), 1);
        assert_eq!(
            puts[0],
            json!({"id": "slack", "put": {
                "base_revision": "r17",
                "values": {"channels": ["C0123", "C0456"], "interval_minutes": 5, "my_handle": "zzz-2"},
                "secrets": {"api_token": TYPED},
            }})
        );
        let kept = open.form.read_with(cx, |f, cx| {
            let typed = f.secrets.values().map(|s| s.read(cx).value().to_string());
            let form = f
                .form
                .as_ref()
                .map(|f| format!("{:?}", f.fields()))
                .unwrap_or_default();
            (typed.collect::<String>(), form)
        });
        assert!(
            !kept.0.contains("TESTONLY") && !kept.1.contains("TESTONLY"),
            "{kept:?}"
        );
        let words = open.form.read_with(cx, |f, _| f.restart.clone());
        assert_eq!(
            words,
            Some(vec!["Token".to_owned(), "Your handle".to_owned()])
        );
        assert!(cx.debug_bounds("settings-restart-bar").is_some());

        // Saved: nothing changed, so Save does nothing.
        click(cx, "settings-save");
        cx.run_until_parked();
        assert_eq!(sent(&open.daemon, "bridges.settings_put").len(), 1);

        cx.executor().advance_clock(crate::api::store::CACHE_EVERY);
        cx.run_until_parked();
        let cache = open.dir.path().join("cache").join(crate::api::cache::FILE);
        let cached = std::fs::read_to_string(cache).unwrap_or_default();
        assert!(!cached.contains("TESTONLY"));
        drop(open.store);
    }

    /// Replace… with nothing typed doesn't save: "Needs a value" shows under it, and no PUT
    /// goes. So too after a 422 for another field, which empties what was typed.
    #[gpui::test]
    async fn an_empty_replace_stops_save_and_says_why(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        let token = ix(&open.form, "api_token", cx);
        let handle = handle_input(&open, cx);
        type_into(&handle, "-2", cx);
        let replace: &'static str = Box::leak(format!("settings-replace-{token}").into_boxed_str());
        click(cx, replace);
        assert!(
            cx.debug_bounds("field-problem").is_none(),
            "not as Replace… opens"
        );
        click(cx, "settings-save");
        cx.run_until_parked();
        assert!(sent(&open.daemon, "bridges.settings_put").is_empty());
        let row = cx
            .debug_bounds("settings-field-api_token")
            .expect("the row");
        let problem = cx.debug_bounds("field-problem").expect("Needs a value");
        assert!(row.contains(&problem.center()));

        // Typed, Save goes; the bridge refuses the handle, and the token is typed again.
        let refused: Response = serde_json::from_value(json!({"id": 0, "error": {
            "code": "invalid_settings", "message": "refused",
            "problems": [{"path": "my_handle", "message": "Unknown handle"}]}}))
        .unwrap();
        open.daemon.answer_with("bridges.settings_put", refused);
        let secret = open.form.read_with(cx, |f, _| f.secrets[&token].clone());
        type_into(&secret, TYPED, cx);
        click(cx, "settings-save");
        until(&open.form, cx, |f| !f.saving).await;
        assert_eq!(sent(&open.daemon, "bridges.settings_put").len(), 1);
        type_into(&handle, "z", cx);
        click(cx, "settings-save");
        cx.run_until_parked();
        assert_eq!(
            sent(&open.daemon, "bridges.settings_put").len(),
            1,
            "the token would go unreplaced"
        );
        let messages = open.form.read_with(cx, |f, _| {
            f.form
                .as_ref()
                .map(|f| f.problems(token))
                .unwrap_or_default()
        });
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].message, "Needs a value");
    }

    /// Restart, pressed while a Save is out, leaves that Save as it is: still busy, its answer
    /// still taken.
    #[gpui::test]
    async fn restart_during_a_save_leaves_the_save_alone(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        let handle = handle_input(&open, cx);
        type_into(&handle, "-2", cx);
        click(cx, "settings-save");
        until(&open.form, cx, |f| !f.saving && f.restart.is_some()).await;

        open.daemon.silence("bridges.settings_put");
        let handle = handle_input(&open, cx);
        type_into(&handle, "3", cx);
        click(cx, "settings-save");
        cx.run_until_parked();
        assert!(open.form.read_with(cx, |f, _| f.saving));
        click(cx, "settings-restart");
        cx.run_until_parked();
        assert!(open.daemon.wait_for("bridges.restart", 1));
        assert_eq!(sent(&open.daemon, "bridges.restart").len(), 1);
        assert!(
            open.form.read_with(cx, |f, _| f.saving),
            "the Save is still out"
        );
    }

    /// Clear sends the secret as null, and Set becomes Not set once saved.
    #[gpui::test]
    async fn clear_sends_null_for_the_secret(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        let token = ix(&open.form, "api_token", cx);
        click(
            cx,
            Box::leak(format!("settings-clear-{token}").into_boxed_str()),
        );
        click(cx, "settings-save");
        until(&open.form, cx, |f| !f.saving).await;
        let puts = sent(&open.daemon, "bridges.settings_put");
        assert_eq!(puts[0]["put"]["secrets"], json!({"api_token": null}));
        let draft = open.form.read_with(cx, |f, _| {
            f.form.as_ref().unwrap().fields()[token].draft.clone()
        });
        assert_eq!(
            draft,
            Draft::Secret {
                set: false,
                edit: SecretEdit::Keep
            }
        );
    }

    /// A 422's problems go under their fields; one the form can't place goes at its top, with
    /// its path. The edits stay.
    #[gpui::test]
    async fn the_bridges_problems_go_under_their_fields(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        open.daemon.answer_with(
            "bridges.settings_put",
            error(
                json!({"code": "invalid_settings", "message": "the bridge refused the settings",
                "problems": [
                    {"path": "interval_minutes", "message": "Slack allows every 2 min at most"},
                    {"path": "workspace.id", "message": "Unknown workspace"},
                ]}),
            ),
        );
        type_into(&handle_input(&open, cx), "-2", cx);
        click(cx, "settings-save");
        until(&open.form, cx, |f| !f.saving).await;
        cx.run_until_parked();
        let interval = ix(&open.form, "interval_minutes", cx);
        let (under, top, changed) = open.form.read_with(cx, |f, _| {
            let form = f.form.as_ref().unwrap();
            (
                form.problems(interval),
                form.top_problems().to_vec(),
                form.is_changed(),
            )
        });
        assert_eq!(under[0].message, "Slack allows every 2 min at most");
        assert_eq!(top, vec!["workspace.id: Unknown workspace".to_owned()]);
        assert!(changed);
        assert!(cx.debug_bounds("settings-save").is_some());
    }

    /// QA 86b5b95/01, as QA did it: a bridge whose values leave its defaulted keys out. The
    /// page shows each default (a number's as its placeholder); a Save sends only what the
    /// person set; after Reload and on a page opened again, the same.
    #[gpui::test]
    async fn defaults_show_and_stay_unsent_through_save_and_reload(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        let mut answer = serde_json::from_slice::<Value>(
            &std::fs::read(
                crate::api::fake::Goldens::dir().join("methods/bridges.settings_get.json"),
            )
            .unwrap(),
        )
        .unwrap()["response"]
            .clone();
        answer["result"]["schema"] = json!({"type": "object", "properties": {
            "my_handle": {"type": "string", "title": "Your handle", "x-order": 1},
            "interval_minutes": {"type": "integer", "title": "Scan every", "default": 5, "x-order": 2},
            "region": {"type": "string", "enum": ["eu-1", "us-1"], "default": "eu-1", "x-order": 3},
            "channels": {"type": "array", "title": "Channels", "items": {"type": "string"},
                         "default": ["C0123"], "x-order": 4},
            "notify": {"type": "object", "title": "Notify", "x-order": 5, "properties": {
                "enabled": {"type": "boolean", "title": "Notify me", "default": true}}}}});
        answer["result"]["settings"]["values"] = json!({"my_handle": "zzz"});
        let answering = |answer: &Value| {
            open.daemon.answer_with(
                "bridges.settings_get",
                serde_json::from_value(answer.clone()).unwrap(),
            )
        };
        answering(&answer);
        let shows_defaults = |cx: &mut VisualTestContext| {
            open.form.read_with(cx, |f, cx| {
                let form = f.form.as_ref().expect("the form");
                let at = |name: &str| form.find(name).expect(name);
                let interval = &f.texts[&at("interval_minutes")];
                assert_eq!(interval.read(cx).value().as_ref(), "");
                assert_eq!(
                    form.fields()[at("interval_minutes")].placeholder.as_deref(),
                    Some("5")
                );
                assert_eq!(
                    form.fields()[at("region")].draft,
                    Draft::Text("eu-1".into())
                );
                assert_eq!(
                    form.fields()[at("channels")].draft,
                    Draft::List(vec!["C0123".into()])
                );
                assert_eq!(form.fields()[at("notify.enabled")].draft, Draft::Bool(true));
                assert!(!form.is_changed(), "showing a default changes nothing");
            })
        };
        open.form
            .update_in(cx, |f, window, cx| f.reload(window, cx));
        until(&open.form, cx, |f| {
            f.form.as_ref().is_some_and(|f| f.find("region").is_some())
        })
        .await;
        cx.run_until_parked();
        shows_defaults(cx);

        type_into(&handle_input(&open, cx), "-2", cx);
        click(cx, "settings-save");
        until(&open.form, cx, |f| !f.saving).await;
        assert!(open.daemon.wait_for("bridges.settings_put", 1));
        assert_eq!(
            sent(&open.daemon, "bridges.settings_put")[0]["put"]["values"],
            json!({"my_handle": "zzz-2"})
        );

        // Changed elsewhere › Reload, then the page opened again.
        answer["result"]["settings"]["values"] = json!({"my_handle": "zzz-2"});
        answer["result"]["settings"]["revision"] = json!("r18");
        answering(&answer);
        open.form
            .update_in(cx, |f, window, cx| f.reload(window, cx));
        until(&open.form, cx, |f| {
            f.form.as_ref().is_some_and(|f| f.base().as_str() == "r18")
        })
        .await;
        cx.run_until_parked();
        shows_defaults(cx);
    }

    /// QA 86b5b95 note: a root field placed after a group by its x-order is a card of its own,
    /// 24 below the group's, as a titled section is.
    #[gpui::test]
    async fn a_field_after_a_group_is_its_own_card_24_below(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        let mut answer = serde_json::from_slice::<Value>(
            &std::fs::read(
                crate::api::fake::Goldens::dir().join("methods/bridges.settings_get.json"),
            )
            .unwrap(),
        )
        .unwrap()["response"]
            .clone();
        answer["result"]["schema"] = json!({"type": "object", "properties": {
            "my_handle": {"type": "string", "title": "Your handle", "x-order": 1},
            "notify": {"type": "object", "title": "Notify", "x-order": 2, "properties": {
                "enabled": {"type": "boolean", "title": "Notify me"}}},
            "region": {"type": "string", "title": "Region", "x-order": 3}}});
        open.daemon.answer_with(
            "bridges.settings_get",
            serde_json::from_value(answer).unwrap(),
        );
        open.form
            .update_in(cx, |f, window, cx| f.reload(window, cx));
        until(&open.form, cx, |f| {
            f.form.as_ref().is_some_and(|f| f.find("region").is_some())
        })
        .await;
        cx.run_until_parked();
        let group = cx.debug_bounds("settings-group-1").expect("Notify's card");
        let after = cx.debug_bounds("settings-group-2").expect("Region's card");
        assert_eq!(after.top() - group.bottom(), px(24.));
    }

    /// QA 86b5b95/04: Save's other errors go at the top of the form, where the 422's
    /// unplaced problem goes, not beside Save; Save pressed with the top scrolled past brings
    /// the page back to it.
    #[gpui::test]
    async fn saves_errors_show_at_the_top_and_in_view(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        open.daemon.answer_with(
            "bridges.settings_put",
            error(json!({"code": "unavailable", "message": "", "failure": {"kind": "timeout"}})),
        );
        // A short window: the form runs past it, and Save is at its bottom.
        cx.simulate_resize(gpui::size(px(1024.), px(680.)));
        type_into(&handle_input(&open, cx), "-2", cx);
        open.view.update(cx, |v, cx| {
            v.page_scroll.set_offset(gpui::point(px(0.), px(-1e6)));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-group-0").is_none_or(|g| {
            g.top() < open.view.read_with(cx, |v, _| v.page_scroll.bounds().top())
        }));
        // ⌘S, as QA pressed it, from the field at the top.
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-s"
        } else {
            "ctrl-s"
        });
        assert!(open.daemon.wait_for("bridges.settings_put", 1));
        until(&open.form, cx, |f| !f.saving && f.failure.is_some()).await;
        cx.run_until_parked();
        let words = "Slack didn't answer in time. Its settings may have changed";
        assert_eq!(
            open.form.read_with(cx, |f, _| f.failure.clone()).as_deref(),
            Some(words)
        );
        let problem = cx.debug_bounds("field-problem").expect("the error, once");
        let first = cx
            .debug_bounds("settings-group-0")
            .expect("the first section");
        assert!(
            problem.bottom() <= first.top(),
            "{problem:?} above {first:?}"
        );
        let save = cx.debug_bounds("settings-save").expect("Save");
        assert!(problem.bottom() < save.top(), "not beside Save");
        let view = open.view.read_with(cx, |v, _| v.page_scroll.bounds());
        assert!(
            view.top() <= problem.top() && problem.bottom() <= view.bottom(),
            "in view: {problem:?} in {view:?}"
        );
    }

    /// A 409 shows "Changed elsewhere" and keeps the edits; Reload asks again and drops them.
    #[gpui::test]
    async fn a_conflict_keeps_the_edits_until_reload(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        open.daemon.answer_with(
            "bridges.settings_put",
            error(json!({"code": "conflict", "message": "the settings changed since r17", "revision": "r18"})),
        );
        type_into(&handle_input(&open, cx), "-2", cx);
        click(cx, "settings-save");
        until(&open.form, cx, |f| !f.saving).await;
        cx.run_until_parked();
        assert!(open.form.read_with(cx, |f, _| f.elsewhere));
        assert!(cx.debug_bounds("settings-elsewhere").is_some());
        assert!(
            open.form
                .read_with(cx, |f, _| f.form.as_ref().unwrap().is_changed())
        );

        click(cx, "settings-reload");
        until(&open.form, cx, |f| {
            f.form.as_ref().is_some_and(|f| !f.is_changed())
        })
        .await;
        assert_eq!(sent(&open.daemon, "bridges.settings_get").len(), 2);
        assert!(!open.form.read_with(cx, |f, _| f.elsewhere));
        assert_eq!(
            handle_input(&open, cx).read_with(cx, |i, _| i.value().to_string()),
            "zzz"
        );
    }

    /// A newer settings revision on the bridges topic reloads a form with no edits silently,
    /// and shows "Changed elsewhere" over one with edits, which stay.
    #[gpui::test]
    async fn a_newer_revision_reloads_or_shows_changed_elsewhere(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        let mut newer = serde_json::from_slice::<Value>(
            &std::fs::read(
                crate::api::fake::Goldens::dir().join("methods/bridges.settings_get.json"),
            )
            .unwrap(),
        )
        .unwrap()["response"]
            .clone();
        newer["result"]["settings"]["revision"] = json!("r18");
        newer["result"]["settings"]["values"]["my_handle"] = json!("zed");
        open.daemon.answer_with(
            "bridges.settings_get",
            serde_json::from_value(newer).unwrap(),
        );

        push(&open.daemon, 413, slack_at(&open.daemon, "r18"));
        until(&open.form, cx, |f| {
            f.form.as_ref().is_some_and(|f| f.base().as_str() == "r18")
        })
        .await;
        cx.run_until_parked();
        assert_eq!(
            handle_input(&open, cx).read_with(cx, |i, _| i.value().to_string()),
            "zed"
        );
        assert!(!open.form.read_with(cx, |f, _| f.elsewhere));

        type_into(&handle_input(&open, cx), "-2", cx);
        push(&open.daemon, 414, slack_at(&open.daemon, "r19"));
        until(&open.form, cx, |f| f.elsewhere).await;
        assert_eq!(
            sent(&open.daemon, "bridges.settings_get").len(),
            2,
            "no reload over edits"
        );
        assert_eq!(
            handle_input(&open, cx).read_with(cx, |i, _| i.value().to_string()),
            "zed-2"
        );
    }

    /// Where the focus is when ⌘S is pressed.
    #[derive(Clone, Copy, Debug)]
    enum Focus {
        Field,
        Sidebar,
        Nothing,
    }

    /// ⌘S saves wherever the focus is in the window: in a field, on the sidebar's row, or on
    /// nothing (QA 86b5b95/02).
    #[gpui::test]
    async fn the_save_key_saves_wherever_the_focus_is(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        for (n, focus) in [Focus::Field, Focus::Sidebar, Focus::Nothing]
            .into_iter()
            .enumerate()
        {
            type_into(&handle_input(&open, cx), "-", cx);
            match focus {
                Focus::Field => {}
                Focus::Sidebar => cx.update(|window, cx| {
                    let row = open.view.read(cx).row_focus[1].clone();
                    row.focus(window, cx);
                }),
                Focus::Nothing => cx.update(|window, cx| window.blur(cx)),
            }
            cx.run_until_parked();
            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-s"
            } else {
                "ctrl-s"
            });
            assert!(
                open.daemon.wait_for("bridges.settings_put", n + 1),
                "{focus:?}"
            );
            until(&open.form, cx, |f| !f.saving).await;
            cx.run_until_parked();
        }
        let puts = sent(&open.daemon, "bridges.settings_put");
        assert_eq!(puts[0]["put"]["values"]["my_handle"], "zzz-");
        assert_eq!(puts[2]["put"]["values"]["my_handle"], "zzz---");
    }

    /// ⌘S on a page that isn't a bridge's does nothing.
    #[gpui::test]
    async fn the_save_key_off_a_bridges_page_does_nothing(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        type_into(&handle_input(&open, cx), "-2", cx);
        open.view
            .update_in(cx, |v, window, cx| v.show(Page::Bridges, window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-s"
        } else {
            "ctrl-s"
        });
        cx.run_until_parked();
        assert!(sent(&open.daemon, "bridges.settings_put").is_empty());
    }

    /// Keys, strings, numbers and words, and punctuation, each by its bytes; what isn't JSON
    /// is left in the text's colour.
    #[test]
    fn json_is_coloured_by_its_tokens() {
        let text = "{\n  \"a\\\"b\": [\"x\", -1.5e3, true, null],\n  \"c\" : nope\n}";
        let shown: Vec<(&str, Token)> = json_tokens(text)
            .into_iter()
            .map(|(r, t)| (text.get(r).unwrap(), t))
            .collect();
        use Token::*;
        assert_eq!(
            shown,
            vec![
                ("{", Punct),
                ("\"a\\\"b\"", Key),
                (":", Punct),
                ("[", Punct),
                ("\"x\"", String),
                (",", Punct),
                ("-1.5e3", Number),
                (",", Punct),
                ("true", Number),
                (",", Punct),
                ("null", Number),
                ("]", Punct),
                (",", Punct),
                ("\"c\"", Key),
                (":", Punct),
                ("}", Punct),
            ]
        );
        // An unclosed string ends with the text.
        assert_eq!(json_tokens("\"ab"), vec![(0..3, String)]);
    }

    fn json_area(open: &Open, cx: &mut VisualTestContext) -> Entity<TextareaState> {
        open.form
            .read_with(cx, |f, _| f.json.as_ref().map(|(a, _)| a.clone()))
            .expect("Edit as JSON is open")
    }

    /// Replaces the JSON's text, as a person selecting it all and typing.
    fn retype_json(open: &Open, text: &str, cx: &mut VisualTestContext) {
        let area = json_area(open, cx);
        cx.update(|window, cx| area.update(cx, |a, cx| a.focus(window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
        cx.simulate_input(text);
        cx.run_until_parked();
    }

    /// Edit as JSON shows the form's values with the set secret masked; what is typed there
    /// sets the fields, and a secret changed there, or text that isn't JSON, says why and
    /// holds Save back.
    #[gpui::test]
    async fn edit_as_json_shows_and_sets_the_values(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        click(cx, "settings-json");
        let shown = json_area(&open, cx).read_with(cx, |a, _| a.value().to_string());
        assert_eq!(
            shown,
            "{\n  \"api_token\": \"••••••••\",\n  \"channels\": [\"C0123\", \"C0456\"],\n  \"interval_minutes\": 5,\n  \"my_handle\": \"zzz\"\n}"
        );
        let colours = json_area(&open, cx).read_with(cx, |a, _| a.decorations().len());
        assert_eq!(colours, json_tokens(&shown).len());

        let edited = shown.replace("\"zzz\"", "\"zed\"").replace(": 5,", ": 7,");
        retype_json(&open, &edited, cx);
        assert_eq!(
            handle_input(&open, cx).read_with(cx, |i, _| i.value().to_string()),
            "zed"
        );
        let can_save = open
            .form
            .read_with(cx, |f, _| f.form.as_ref().unwrap().can_save());
        assert!(can_save);

        retype_json(&open, &edited.replace("••••••••", "xoxb-1"), cx);
        let error = open.form.read_with(cx, |f, _| {
            f.form.as_ref().unwrap().json_error().map(str::to_owned)
        });
        assert_eq!(
            error.as_deref(),
            Some("api_token: a secret is changed with Replace… or Clear, not here")
        );
        assert!(
            !open
                .form
                .read_with(cx, |f, _| f.form.as_ref().unwrap().can_save())
        );

        retype_json(&open, "{", cx);
        let error = open.form.read_with(cx, |f, _| {
            f.form.as_ref().unwrap().json_error().map(str::to_owned)
        });
        assert!(error.is_some_and(|e| e.starts_with("Not JSON")));

        retype_json(&open, &edited, cx);
        click(cx, "settings-save");
        until(&open.form, cx, |f| !f.saving).await;
        let puts = sent(&open.daemon, "bridges.settings_put");
        assert_eq!(
            puts[0]["put"]["values"],
            json!({"channels": ["C0123", "C0456"], "interval_minutes": 7, "my_handle": "zed"})
        );
        assert_eq!(
            puts[0]["put"].get("secrets"),
            None,
            "the masked secret isn't sent"
        );
    }

    /// The page scrolled to `y` (0 its top; a large negative its bottom).
    fn scroll_page(open: &Open, y: f32, cx: &mut VisualTestContext) {
        open.view.update(cx, |v, cx| {
            v.page_scroll.set_offset(gpui::point(px(0.), px(y)));
            cx.notify();
        });
        cx.run_until_parked();
    }

    /// Whether what `selector` draws has its top inside the page's visible part.
    fn in_view(open: &Open, selector: &'static str, cx: &mut VisualTestContext) -> bool {
        let page = open.view.read_with(cx, |v, _| v.page_scroll.bounds());
        cx.debug_bounds(selector)
            .is_some_and(|b| b.top() >= page.top() && b.top() <= page.bottom() - px(44.))
    }

    fn press_save(cx: &mut VisualTestContext) {
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-s"
        } else {
            "ctrl-s"
        });
        cx.run_until_parked();
    }

    /// QA 34fbb34/03: a value the form refuses, typed in Edit as JSON, is named under the JSON
    /// by its key. ⌘S from the JSON moves nothing (the reason is in view); from anywhere else it
    /// brings the field into view. Nothing is sent.
    #[gpui::test]
    async fn a_refused_value_is_named_at_the_json_and_brought_into_view(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        // Short, so the page scrolls.
        cx.simulate_resize(gpui::size(px(1024.), px(420.)));
        cx.run_until_parked();
        click(cx, "settings-json");
        let shown = json_area(&open, cx).read_with(cx, |a, _| a.value().to_string());
        assert!(cx.debug_bounds("settings-json-problem").is_none());
        retype_json(&open, &shown.replace(": 5,", ": 0,"), cx);
        let named = open.form.read_with(cx, |f, _| {
            let form = f.form.as_ref().unwrap();
            (form.json_error().is_none(), form.first_problem())
        });
        let interval = ix(&open.form, "interval_minutes", cx);
        assert_eq!(
            named,
            (
                true,
                Some((interval, "interval_minutes: At least 1 min".into()))
            )
        );
        assert!(cx.debug_bounds("settings-json-problem").is_some());

        let before = open.view.read_with(cx, |v, _| v.page_scroll.offset());
        press_save(cx);
        let after = open.view.read_with(cx, |v, _| v.page_scroll.offset());
        assert_eq!(before, after, "from the JSON, nothing moves");

        scroll_page(&open, -1e6, cx);
        let field = "settings-field-interval_minutes";
        assert!(!in_view(&open, field, cx), "scrolled past");
        cx.update(|window, cx| window.blur(cx));
        press_save(cx);
        assert!(in_view(&open, field, cx), "⌘S brought it into view");
        assert!(sent(&open.daemon, "bridges.settings_put").is_empty());
    }

    /// ⌘S lands on the reason: JSON that doesn't read alone brings its line under the JSON into
    /// view; with a refused field as well, the field.
    #[gpui::test]
    async fn the_save_key_brings_the_jsons_own_error_or_the_field(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        // Short, so the page scrolls.
        cx.simulate_resize(gpui::size(px(1024.), px(420.)));
        cx.run_until_parked();
        type_into(&handle_input(&open, cx), "!", cx);
        click(cx, "settings-json");
        let shown = json_area(&open, cx).read_with(cx, |a, _| a.value().to_string());
        retype_json(&open, "{", cx);
        let error = open.form.read_with(cx, |f, _| {
            f.form.as_ref().unwrap().json_error().map(str::to_owned)
        });
        assert!(error.is_some_and(|e| e.starts_with("Not JSON")));
        scroll_page(&open, 0., cx);
        assert!(!in_view(&open, "settings-json-problem", cx), "below");
        cx.update(|window, cx| window.blur(cx));
        press_save(cx);
        assert!(
            in_view(&open, "settings-json-problem", cx),
            "the JSON's line"
        );

        // A refused field as well (0 typed in the JSON, then the JSON broken): the field.
        retype_json(&open, &shown.replace(": 5,", ": 0,"), cx);
        retype_json(&open, "{", cx);
        let interval = ix(&open.form, "interval_minutes", cx);
        let both = open.form.read_with(cx, |f, _| {
            let form = f.form.as_ref().unwrap();
            (
                form.json_error().is_some(),
                form.first_problem().map(|(ix, _)| ix),
            )
        });
        assert_eq!(both, (true, Some(interval)));
        scroll_page(&open, -1e6, cx);
        let field = "settings-field-interval_minutes";
        assert!(!in_view(&open, field, cx), "scrolled past");
        cx.update(|window, cx| window.blur(cx));
        press_save(cx);
        assert!(in_view(&open, field, cx), "the field, not the JSON");
        assert!(sent(&open.daemon, "bridges.settings_put").is_empty());
    }

    /// A Save started with Save below the window brings it up, 16 over the window's bottom.
    #[gpui::test]
    async fn a_save_started_above_save_brings_it_up(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        cx.simulate_resize(gpui::size(px(1024.), px(420.)));
        cx.run_until_parked();
        open.daemon.silence("bridges.settings_put");
        scroll_page(&open, 0., cx);
        type_into(&handle_input(&open, cx), "!", cx);
        let page = open.view.read_with(cx, |v, _| v.page_scroll.bounds());
        let save = cx.debug_bounds("settings-save").expect("Save");
        assert!(save.bottom() > page.bottom(), "below: {save:?} {page:?}");
        press_save(cx);
        assert!(open.daemon.wait_for("bridges.settings_put", 1));
        cx.run_until_parked();
        let save = cx.debug_bounds("settings-save").expect("Save");
        assert!(
            (save.bottom() - (page.bottom() - px(16.))).abs() <= px(1.),
            "16 over the bottom: {save:?} {page:?}"
        );
    }

    /// Edit as JSON folded shut with text that doesn't read: the text goes, and Save is the
    /// form's again; nothing holds it back unseen.
    #[gpui::test]
    async fn folding_unread_json_lets_save_go(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        type_into(&handle_input(&open, cx), "!", cx);
        click(cx, "settings-json");
        retype_json(&open, "{", cx);
        let can_save = |cx: &mut VisualTestContext| {
            open.form
                .read_with(cx, |f, _| f.form.as_ref().unwrap().can_save())
        };
        assert!(!can_save(cx));
        click(cx, "settings-json");
        assert!(can_save(cx), "folded: the form's own state");
        click(cx, "settings-json");
        let shown = json_area(&open, cx).read_with(cx, |a, _| a.value().to_string());
        assert!(shown.contains("\"zzz!\""), "{shown}");
    }

    /// QA 34fbb34/02: Revert puts Edit as JSON back to the saved values, whatever was typed
    /// there (a value the form takes, or one it refuses), so the next keystroke brings nothing
    /// back.
    #[gpui::test]
    async fn revert_puts_the_json_back(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        click(cx, "settings-json");
        let shown = json_area(&open, cx).read_with(cx, |a, _| a.value().to_string());
        let interval = ix(&open.form, "interval_minutes", cx);
        for edit in [": 9,", ": 5.0,"] {
            retype_json(&open, &shown.replace(": 5,", edit), cx);
            let changed = open
                .form
                .read_with(cx, |f, _| f.form.as_ref().unwrap().is_changed());
            assert!(changed, "{edit}");
            click(cx, "settings-revert");
            let area = json_area(&open, cx);
            assert_eq!(
                area.read_with(cx, |a, _| a.value().to_string()),
                shown,
                "{edit}"
            );
            let input = open.form.read_with(cx, |f, _| f.texts[&interval].clone());
            assert_eq!(input.read_with(cx, |i, _| i.value().to_string()), "5");
            // One keystroke more in the JSON: still nothing to save.
            cx.update(|window, cx| area.update(cx, |a, cx| a.focus(window, cx)));
            cx.simulate_input(" ");
            cx.run_until_parked();
            let changed = open
                .form
                .read_with(cx, |f, _| f.form.as_ref().unwrap().is_changed());
            assert!(!changed, "{edit}: the edit taken back came back");
        }
    }

    /// QA 9362966/01: a string and a list's item show what they hold, `->` as typed: Inter
    /// with its contextual alternates off, which would draw it as "→".
    #[gpui::test]
    async fn a_field_shows_what_it_holds(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        let handle = handle_input(&open, cx);
        let channels = ix(&open.form, "channels", cx);
        let item = open
            .form
            .read_with(cx, |f, _| f.items[&channels][0].clone());
        type_into(&item, "->x>=y!=z", cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(
            item.read_with(cx, |i, _| i.value().to_string()),
            "C0123->x>=y!=z"
        );
        for (what, input) in [("my_handle", &handle), ("channels.0", &item)] {
            let (family, calt) = ui::tests::face_of(input).expect(what);
            assert_eq!(family.as_ref(), crate::assets::SANS, "{what}");
            assert_eq!(calt, Some(false), "{what}: drawn with its alternates on");
        }
    }

    /// QA 34fbb34's note: a Save started from the bottom of the page, at 1024 wide, brings Save
    /// into view; waiting on the bridge, Save shows it (busy, its spinner before its label),
    /// and it isn't sent twice, by a click or the key.
    #[gpui::test]
    async fn a_save_under_way_shows_it_and_isnt_sent_twice(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        cx.simulate_resize(gpui::size(px(1024.), px(420.)));
        cx.run_until_parked();
        open.daemon.silence("bridges.settings_put");
        type_into(&handle_input(&open, cx), "!", cx);
        let ready = cx.debug_bounds("settings-save").expect("Save");
        scroll_page(&open, -1e6, cx);
        let whole = |cx: &mut VisualTestContext| {
            let page = open.view.read_with(cx, |v, _| v.page_scroll.bounds());
            let save = cx.debug_bounds("settings-save").expect("Save");
            save.top() >= page.top() && save.bottom() <= page.bottom()
        };
        assert!(!whole(cx), "Save scrolled out of view");
        cx.update(|window, cx| window.blur(cx));
        press_save(cx);
        assert!(open.daemon.wait_for("bridges.settings_put", 1));
        cx.run_until_parked();
        assert!(!saved(&open, cx), "waiting");
        assert!(whole(cx), "Save in view");
        let busy = cx.debug_bounds("settings-save").expect("Save");
        assert_eq!(
            busy.size.width - ready.size.width,
            px(20.),
            "the spinner and its gap: {ready:?} then {busy:?}"
        );
        click(cx, "settings-save");
        press_save(cx);
        assert_eq!(sent(&open.daemon, "bridges.settings_put").len(), 1);
    }

    #[gpui::test]
    async fn a_secrets_problem_shows_under_it(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        let confluence = crate::settings_window::add_dialog::tests::confluence_settings();
        open.daemon.answer_with("bridges.settings_get", confluence);
        open.form
            .update_in(cx, |f, window, cx| f.reload(window, cx));
        until(&open.form, cx, |f| {
            f.form.as_ref().is_some_and(|f| f.find("token").is_some())
        })
        .await;
        cx.run_until_parked();
        let url = ix(&open.form, "base_url", cx);
        let url = open.form.read_with(cx, |f, _| f.texts[&url].clone());
        type_into(&url, "https://acme.atlassian.net/wiki", cx);
        click(cx, "settings-save");
        assert!(sent(&open.daemon, "bridges.settings_put").is_empty());
        let field = cx.debug_bounds("settings-field-token").expect("the row");
        let problem = cx.debug_bounds("field-problem").expect("its problem");
        assert!(field.contains(&problem.center()), "{field:?} {problem:?}");
    }

    /// A page known from the cache before the daemon answers asks for its settings again once
    /// the daemon does.
    #[gpui::test]
    async fn the_settings_are_asked_for_again_once_the_daemon_answers(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        crate::api::store::tests::cached(dir.path(), "2026-12-15T09:00:00Z".parse().unwrap());
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.knows_bridges() && !s.client().live()).await;
        let (view, cx) = rooted(Page::Bridge(id("slack")), cx);
        let form = view.read_with(cx, |v, _| v.forms.get(&id("slack")).cloned());
        let form = form.expect("Slack's page made its form");
        until(&form, cx, |f| matches!(f.load, Load::Unreadable(_))).await;

        let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        until(&store, cx, |s| s.client().live()).await;
        until(&form, cx, |f| f.form.is_some()).await;
        assert_eq!(sent(&daemon, "bridges.settings_get").len(), 1);
    }

    /// Edits are the window's: they outlive leaving the page while it is open.
    #[gpui::test]
    async fn edits_outlive_leaving_the_page(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        type_into(&handle_input(&open, cx), "-2", cx);
        cx.update(|window, cx| {
            open.view
                .update(cx, |v, cx| v.show(Page::Bridges, window, cx))
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            open.view
                .update(cx, |v, cx| v.show(Page::Bridge(id("slack")), window, cx))
        });
        cx.run_until_parked();
        assert_eq!(
            handle_input(&open, cx).read_with(cx, |i, _| i.value().to_string()),
            "zzz-2"
        );
        assert!(
            open.form
                .read_with(cx, |f, _| f.form.as_ref().unwrap().is_changed())
        );
        assert!(saved(&open, cx));
        assert_eq!(sent(&open.daemon, "bridges.settings_get").len(), 1);
    }

    /// The daemon's answer to `bridges.settings_get` in the example.
    fn the_settings() -> Response {
        let golden = serde_json::from_slice::<Value>(
            &std::fs::read(
                crate::api::fake::Goldens::dir().join("methods/bridges.settings_get.json"),
            )
            .unwrap(),
        )
        .unwrap();
        serde_json::from_value(golden["response"].clone()).unwrap()
    }

    /// What the daemon answers while the bridge can't be reached.
    fn unavailable() -> Response {
        Response::error(
            0,
            armageddon_proto::local_api::ApiError::new(
                ApiErrorCode::Unavailable,
                "slack isn't answering".to_owned(),
            ),
        )
    }

    /// Slack's page with its settings unread: the bridge didn't answer.
    async fn unread_slack(cx: &mut TestAppContext) -> (Open, &mut VisualTestContext) {
        let dir = tempfile::tempdir().unwrap();
        let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
        daemon.answer_with("bridges.settings_get", unavailable());
        let store = live(dir.path(), cx);
        // If the coverage snapshot arrives after the page opens it schedules
        // another fetch in ten seconds. Advancing the test clock through
        // that real socket call can time it out and reconnect the form.
        until(&store, cx, |s| {
            s.client()
                .has_snapshot(&armageddon_proto::local_api::Topic::Coverage)
                && !s.bridges().is_empty()
        })
        .await;
        let (view, cx) = rooted(Page::Bridge(id("slack")), cx);
        let form = view.read_with(cx, |v, _| v.forms.get(&id("slack")).cloned());
        let form = form.expect("Slack's page made its form");
        until(&form, cx, |f| matches!(f.load, Load::Unreadable(_))).await;
        // Settle all page reads before advancing the virtual timeout clock.
        until(&store, cx, |s| s.coverage(&id("slack")).is_some()).await;
        until(&view, cx, |v| v.recent.settled()).await;
        // These tests advance minutes in one step. The independent page
        // refresh would send a real socket read for Recent at 30 s, then
        // expire it at 40 s without letting the peer run. Keep the form's
        // retry and the client's timeouts running on their original clocks.
        view.update(cx, |v, _| v._ticking = gpui::Task::ready(()));
        cx.run_until_parked();
        let open = Open {
            dir,
            daemon,
            store,
            view,
            form,
        };
        (open, cx)
    }

    /// The bridges topic brings Slack in `status` (its hello as it was).
    fn with_status(open: &Open, status: Value, cx: &mut VisualTestContext) {
        let mut bridge = open.form.read_with(cx, |f, _| f.bridge.clone());
        bridge.status = serde_json::from_value(status).unwrap();
        open.form
            .update_in(cx, |f, window, cx| f.bridge_changed(&bridge, window, cx));
        cx.run_until_parked();
    }

    fn unreachable() -> Value {
        json!({"state": "unreachable", "since": "2026-12-15T11:00:00Z", "failures": 3})
    }

    fn degraded() -> Value {
        json!({"state": "degraded", "since": "2026-12-15T11:01:00Z", "message": "Rate-limited"})
    }

    /// The reads the app has sent, counted on its side: exact once the test's executor has
    /// parked, where the fake's count waits on its socket in real time.
    fn reads(open: &Open, cx: &mut VisualTestContext) -> usize {
        open.store.read_with(cx, |s, _| {
            s.client()
                .sent(armageddon_proto::local_api::Method::BridgesSettingsGet)
        })
    }

    fn unread(open: &Open, cx: &mut VisualTestContext) -> bool {
        open.form
            .read_with(cx, |f, _| matches!(f.load, Load::Unreadable(_)))
    }

    /// QA 1b10f83/02: a bridge unreachable, then answering again with no new hello: its form
    /// is read.
    #[gpui::test]
    async fn an_unread_form_reads_once_its_bridge_answers(cx: &mut TestAppContext) {
        let (open, cx) = unread_slack(cx).await;
        with_status(&open, unreachable(), cx);
        assert_eq!(reads(&open, cx), 1, "unreachable: not asked");
        open.daemon
            .answer_with("bridges.settings_get", the_settings());
        with_status(&open, degraded(), cx);
        until(&open.form, cx, |f| f.form.is_some()).await;
        assert_eq!(reads(&open, cx), 2);
    }

    /// QA 1b10f83/02: going to another page and back asks again for a form not read.
    #[gpui::test]
    async fn opening_an_unread_page_asks_again(cx: &mut TestAppContext) {
        let (open, cx) = unread_slack(cx).await;
        for page in [Page::Bridges, Page::Bridge(id("slack"))] {
            cx.update(|window, cx| open.view.update(cx, |v, cx| v.show(page, window, cx)));
            cx.run_until_parked();
        }
        assert_eq!(reads(&open, cx), 2, "asked again as it opened");
        assert!(unread(&open, cx), "still unanswered, the same line");
    }

    /// One read at a time: the state flipping and the page opening while one is in flight send
    /// no other, and the line stays meanwhile.
    #[gpui::test]
    async fn a_read_in_flight_isnt_sent_twice(cx: &mut TestAppContext) {
        let (open, cx) = unread_slack(cx).await;
        open.daemon.silence("bridges.settings_get");
        for status in [unreachable(), degraded(), unreachable(), degraded()] {
            with_status(&open, status, cx);
            assert!(unread(&open, cx), "the line stays while it asks");
        }
        cx.update(|window, cx| {
            open.view
                .update(cx, |v, cx| v.show(Page::Bridge(id("slack")), window, cx))
        });
        cx.run_until_parked();
        assert!(open.daemon.wait_for("bridges.settings_get", 2));
        assert_eq!(reads(&open, cx), 2, "one more read, in flight");
        assert!(unread(&open, cx));
    }

    /// A form read keeps its values and edits through the bridge's states and its page opening
    /// again: nothing is read again.
    #[gpui::test]
    async fn a_form_with_edits_isnt_read_again(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        type_into(&handle_input(&open, cx), "-2", cx);
        with_status(&open, unreachable(), cx);
        with_status(&open, degraded(), cx);
        cx.update(|window, cx| {
            open.view
                .update(cx, |v, cx| v.show(Page::Bridge(id("slack")), window, cx))
        });
        cx.run_until_parked();
        assert_eq!(reads(&open, cx), 1);
        assert_eq!(
            handle_input(&open, cx).read_with(cx, |i, _| i.value().to_string()),
            "zzz-2"
        );
    }

    /// QA e545fec's note: Edit as JSON broken, with no value changed: Revert takes it back to
    /// the saved text.
    #[gpui::test]
    async fn revert_undoes_a_broken_json(cx: &mut TestAppContext) {
        let (open, cx) = slack(cx).await;
        click(cx, "settings-json");
        let shown = json_area(&open, cx).read_with(cx, |a, _| a.value().to_string());
        retype_json(&open, &format!("{shown}{{"), cx);
        let (changed, broken) = open.form.read_with(cx, |f, _| {
            let form = f.form.as_ref().unwrap();
            (form.is_changed(), form.json_error().is_some())
        });
        assert!(!changed && broken, "{changed} {broken}");
        assert!(cx.debug_bounds("settings-json-problem").is_some());
        click(cx, "settings-revert");
        assert_eq!(
            json_area(&open, cx).read_with(cx, |a, _| a.value().to_string()),
            shown
        );
        assert!(cx.debug_bounds("settings-json-problem").is_none());
        let can_save = open
            .form
            .read_with(cx, |f, _| f.form.as_ref().unwrap().can_save());
        assert!(!can_save, "Save as it was: nothing to save");
    }

    fn wait(cx: &mut VisualTestContext, secs: u64) {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(secs));
        cx.run_until_parked();
    }

    /// QA 34da21f/02: a bridge degraded throughout, whose first read wasn't answered, is asked
    /// again 30 s later, and its form is built.
    #[gpui::test]
    async fn an_unread_form_is_asked_again_every_30_s(cx: &mut TestAppContext) {
        let (open, cx) = unread_slack(cx).await;
        with_status(&open, degraded(), cx);
        wait(cx, 29);
        assert_eq!(reads(&open, cx), 1, "not before 30 s");
        open.daemon
            .answer_with("bridges.settings_get", the_settings());
        wait(cx, 1);
        until(&open.form, cx, |f| f.form.is_some()).await;
        assert_eq!(reads(&open, cx), 2);
    }

    /// What a hung daemon (SIGSTOP) leaves unanswered: everything.
    const HUNG: [&str; 4] = ["hello", "bridges.settings_get", "subscribe", "unsubscribe"];

    fn hang(open: &Open) {
        for method in HUNG {
            open.daemon.silence(method);
        }
    }

    /// The daemon answers again, the settings with them, and the client is live. A resumed
    /// daemon answers the hello its connection waits on. The fake can't answer a hello it has
    /// left unanswered, so it ends the connection it has, and the client's reconnect (250 ms
    /// on the test clock) is answered. A connection it hadn't taken yet when it hung up is
    /// answered as it comes: then the client is live with no reconnect. The answers come in
    /// real time, with the clock standing still.
    async fn resume(open: &Open, cx: &mut VisualTestContext) {
        for method in HUNG {
            open.daemon.speak(method);
        }
        open.daemon
            .answer_with("bridges.settings_get", the_settings());
        open.daemon.hang_up();
        until(&open.store, cx, |s| {
            !s.client().connected() || s.client().live()
        })
        .await;
        if !open.store.read_with(cx, |s, _| s.client().live()) {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(250));
            until(&open.store, cx, |s| s.client().live()).await;
        }
        until(&open.view, cx, |v| v.recent.settled()).await;
        cx.run_until_parked();
    }

    /// QA e420403/01: a hung daemon gets one read, however long it hangs. Once it answers
    /// again, the next read waits 30 s: the read the closed connection left in its socket runs
    /// as it resumes, and is over by then (12 s at most, SPEC §17.3).
    #[gpui::test]
    async fn a_hung_daemon_gets_one_read_then_one_30_s_after_it_answers(cx: &mut TestAppContext) {
        let (open, cx) = unread_slack(cx).await;
        with_status(&open, degraded(), cx);
        hang(&open);
        wait(cx, 30);
        assert!(
            open.daemon.wait_for("bridges.settings_get", 2),
            "the tick's"
        );
        // It times out at 50 s, closing the connection; the reconnects meet silence.
        for _ in 0..70 {
            wait(cx, 1);
        }
        assert_eq!(reads(&open, cx), 2, "one read into the hang");
        assert!(open.form.read_with(cx, |f, _| f.timed_out));
        resume(&open, cx).await;
        wait(cx, 29);
        assert_eq!(reads(&open, cx), 2, "nothing at once, nothing before 30 s");
        wait(cx, 1);
        assert!(open.daemon.wait_for("bridges.settings_get", 3));
        until(&open.form, cx, |f| f.form.is_some()).await;
        assert_eq!(reads(&open, cx), 3);
    }

    /// The bridge coming back after a read that timed out waits for the tick too.
    #[gpui::test]
    async fn a_bridge_back_after_a_timeout_waits_for_the_tick(cx: &mut TestAppContext) {
        let (open, cx) = unread_slack(cx).await;
        with_status(&open, degraded(), cx);
        hang(&open);
        wait(cx, 30);
        assert!(open.daemon.wait_for("bridges.settings_get", 2));
        wait(cx, 20);
        resume(&open, cx).await;
        with_status(&open, unreachable(), cx);
        with_status(&open, degraded(), cx);
        wait(cx, 29);
        assert_eq!(reads(&open, cx), 2, "not at once as it comes back");
        wait(cx, 1);
        assert!(open.daemon.wait_for("bridges.settings_get", 3));
        until(&open.form, cx, |f| f.form.is_some()).await;
    }

    /// One tick at a time: a tick set before the read that timed out doesn't fire after the
    /// daemon answers again. The tick armed then replaces it, and its read is the only one.
    #[gpui::test]
    async fn the_tick_after_a_timeout_is_the_only_one(cx: &mut TestAppContext) {
        let (open, cx) = unread_slack(cx).await;
        with_status(&open, degraded(), cx);
        // The first read's tick is due at 30 s. At 1 s the page opens into a hung daemon.
        wait(cx, 1);
        hang(&open);
        cx.update(|window, cx| {
            open.view
                .update(cx, |v, cx| v.show(Page::Bridge(id("slack")), window, cx))
        });
        cx.run_until_parked();
        assert!(open.daemon.wait_for("bridges.settings_get", 2));
        // It times out at 21 s, and the daemon answers again at 21.25 s.
        wait(cx, 20);
        assert!(open.form.read_with(cx, |f, _| f.timed_out));
        resume(&open, cx).await;
        open.daemon.silence("bridges.recent");
        wait(cx, 9);
        assert_eq!(reads(&open, cx), 2, "the tick due at 30 s is gone");
        wait(cx, 21);
        assert!(open.daemon.wait_for("bridges.settings_get", 3));
        until(&open.form, cx, |f| f.form.is_some()).await;
        assert_eq!(reads(&open, cx), 3);
    }

    /// Unreachable, the tick set before goes, and a read failing meanwhile sets none.
    #[gpui::test]
    async fn no_tick_while_unreachable(cx: &mut TestAppContext) {
        let (open, cx) = unread_slack(cx).await;
        with_status(&open, unreachable(), cx);
        assert!(
            open.form
                .read_with(cx, |f, _| !f.tick_pending && f.retry.is_none())
        );
        cx.update(|window, cx| {
            open.view
                .update(cx, |v, cx| v.show(Page::Bridge(id("slack")), window, cx))
        });
        // A second read in flight could hide a retry or time out and force a reconnect.
        until(&open.form, cx, |f| !f.asking).await;
        assert!(
            open.form
                .read_with(cx, |f, _| !f.timed_out && !f.tick_pending)
        );
        assert_eq!(reads(&open, cx), 2, "opening the page asks again");
        open.daemon.silence("bridges.recent");
        wait(cx, 90);
        assert_eq!(
            open.store.read_with(cx, |s, _| s
                .client()
                .sent(armageddon_proto::local_api::Method::Coverage)),
            1,
            "no other read can time out and reconnect during the retry check"
        );
        assert_eq!(reads(&open, cx), 2);
    }

    #[gpui::test]
    async fn no_tick_once_read(cx: &mut TestAppContext) {
        let (open, cx) = unread_slack(cx).await;
        open.daemon
            .answer_with("bridges.settings_get", the_settings());
        cx.update(|window, cx| {
            open.view
                .update(cx, |v, cx| v.show(Page::Bridge(id("slack")), window, cx))
        });
        until(&open.form, cx, |f| f.form.is_some()).await;
        wait(cx, 90);
        assert_eq!(
            reads(&open, cx),
            2,
            "the read on opening, and no tick after it"
        );
    }

    /// A read reopening the page sent 15 s in is still waiting (the client waits 20 s) when the
    /// tick comes at 30 s: the tick sends nothing.
    #[gpui::test]
    async fn no_tick_over_a_read_in_flight(cx: &mut TestAppContext) {
        let (open, cx) = unread_slack(cx).await;
        wait(cx, 15);
        open.daemon.silence("bridges.settings_get");
        cx.update(|window, cx| {
            open.view
                .update(cx, |v, cx| v.show(Page::Bridge(id("slack")), window, cx))
        });
        cx.run_until_parked();
        assert!(open.daemon.wait_for("bridges.settings_get", 2));
        wait(cx, 19);
        assert_eq!(reads(&open, cx), 2, "the tick finds a read in flight");
    }

    /// Offline is the reconnect's to cover: no tick is set.
    #[gpui::test]
    async fn no_tick_when_offline(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        crate::api::store::tests::cached(dir.path(), "2026-12-15T09:00:00Z".parse().unwrap());
        let store = live(dir.path(), cx);
        until(&store, cx, |s| s.knows_bridges() && !s.client().live()).await;
        let (view, cx) = rooted(Page::Bridge(id("slack")), cx);
        let form = view.read_with(cx, |v, _| v.forms.get(&id("slack")).cloned());
        let form = form.expect("Slack's page made its form");
        until(&form, cx, |f| matches!(f.load, Load::Unreadable(_))).await;
        assert!(
            form.read_with(cx, |f, _| f.retry.is_none()),
            "offline: no tick"
        );
    }

    /// The tick is the view's: once the window and its views are gone, nothing is read.
    #[gpui::test]
    async fn the_tick_goes_with_the_view(cx: &mut TestAppContext) {
        let (open, cx) = unread_slack(cx).await;
        let Open {
            dir,
            daemon,
            store,
            view,
            form,
        } = open;
        drop((view, form));
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(60));
        cx.run_until_parked();
        assert_eq!(sent(&daemon, "bridges.settings_get").len(), 1);
        drop((dir, store));
    }
}
