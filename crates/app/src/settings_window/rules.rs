//! Settings → Rules and memory (frame `settings-rules`). The page reads `rules.list` each time it
//! opens, and each write answers the one item it changed. There is no topic: a write that meets
//! another version, finds its item gone or loses its answer reads the page again, and nothing
//! stale stays.
//!
//! The page adds a rule in the person's words saying what it does: guide drafts, never send
//! to a place a bridge declared, or always ask for one kind at one scope. Only guide rules are
//! offered for edit, as theirs are the only words that are the rule; a hide, never or ask
//! rule's words don't drive what it does.

#[cfg(test)]
mod tests;
mod words;

use armageddon_proto::local_api::rules::{
    AddRule, EditMemory, EditRule, GetRuleHistory, ListRules, MAX_MEMORY_CHARS,
    MAX_RULE_NAME_CHARS, MAX_RULES, Memory, RemoveMemory, RemoveRule, Rule, RuleBook, RuleHistory,
    RulePart, SetRuleEnabled, UndoMemory, UndoRule,
};
use armageddon_proto::local_api::{ApiErrorCode, Bridge, Capability, MemoryId, RuleId};
use armageddon_proto::{ActionKind, BridgeId, Ref, ScopeId, StandardActionKind};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use std::collections::HashMap;

use super::bridge_pages::{group, group_row};
use crate::agents::words::visible;
use crate::api::{client::CallError, store::Store};
use crate::clock::Clock;
use crate::theme::States;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, Choice, ChoiceAt, IconSize, text};
use words::*;

/// What a write or a field is about.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Item {
    Rule(RuleId),
    Memory(MemoryId),
}

impl Item {
    fn memory(&self) -> bool {
        matches!(self, Item::Memory(_))
    }

    fn key(&self) -> String {
        match self {
            Item::Rule(id) => format!("rule-{id}"),
            Item::Memory(id) => format!("memory-{id}"),
        }
    }
}

/// Add rule's doing: what the rule does, and where.
#[derive(Clone, Debug, PartialEq)]
enum Doing {
    /// Guides drafts: all, or one bridge's.
    Drafts(Option<BridgeId>),
    /// Never sends to a place a bridge declared.
    Never { bridge: BridgeId, target: Ref },
    /// Asks first for one declared kind at one declared scope.
    Ask {
        bridge: BridgeId,
        kind: ActionKind,
        scope: ScopeId,
    },
}

impl Default for Doing {
    fn default() -> Self {
        Self::Drafts(None)
    }
}

/// The add menu's open page.
#[derive(Clone, Debug)]
enum Menu {
    /// What the rule does.
    What,
    /// Drafts: all, or one bridge.
    Drafts,
    /// Never's places.
    Places,
    /// Ask's kinds.
    Kinds,
    /// Ask's scopes, for the kind's bridge.
    Scopes(BridgeId, ActionKind),
}

/// What picking an add-menu row does: open another page, or choose the doing and close.
#[derive(Clone, Debug)]
enum Pick {
    Page(Menu),
    Doing(Doing),
}

/// A field in place: a guide rule's new words, an item's new words.
struct Field {
    /// `None`: Add rule.
    item: Option<Item>,
    input: Entity<InputState>,
    /// What it holds, as last changed.
    input_value: String,
    /// Why the daemon refused its words.
    problem: Option<String>,
    _enter: Subscription,
}

enum History {
    Loading,
    Shown(RuleHistory),
    Failed,
}

/// Where a note shows: under Rules, or under Memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Under {
    Rules,
    Memory,
}

#[derive(Default)]
pub(super) struct Rules {
    book: Option<RuleBook>,
    /// Why there is no book: not served, or the read failed.
    unread: Option<&'static str>,
    reading: bool,
    /// A write waits for its answer: no other goes out meanwhile.
    writing: bool,
    online: bool,
    field: Option<Field>,
    /// Add rule's doing: what the rule does, and where.
    doing: Doing,
    /// The add menu's open page.
    menu: Option<Menu>,
    history: Option<(RuleId, History)>,
    /// The row under the pointer, whose tools show.
    hovered: Option<String>,
    /// The rows whose tools the last frame drew shown.
    #[cfg(test)]
    tools_shown: Vec<String>,
    note: Option<(Under, &'static str)>,
    focus: HashMap<String, FocusHandle>,
    _read: Option<Task<()>>,
    _write: Option<Task<()>>,
    _history: Option<Task<()>>,
}

fn can(capability: Capability, cx: &App) -> bool {
    Store::global(cx).is_some_and(|s| s.read(cx).can(capability))
}

fn bridges(cx: &App) -> Vec<Bridge> {
    Store::global(cx)
        .map(|s| s.read(cx).bridges().to_vec())
        .unwrap_or_default()
}

/// What answers a write: the item it changed.
enum Answered {
    Rule(Rule),
    Memory(Memory),
}

/// What the page reads again for, and says when it has.
enum Outcome {
    Done(Answered),
    /// Read again and say this, dropping every field, history and removed row.
    Reload(&'static str),
    /// Read again and say this, keeping the field's words unless the list shows them.
    Lost,
    /// The daemon refused what the rule does (an old daemon, before never and ask): the field
    /// and its words stay, with the old-daemon line.
    RefusedPart,
    /// The field's words were refused: say why under it.
    Refused,
    /// Say this, and change nothing.
    Note(&'static str),
}

impl Rules {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::default();
        if let Some(store) = Store::global(cx) {
            cx.observe_in(&store, window, |this, store, _, cx| {
                let online = store.read(cx).can(Capability::Read);
                if online && !this.online {
                    this.load(cx);
                }
                this.online = online;
                cx.notify();
            })
            .detach();
            this.online = store.read(cx).can(Capability::Read);
            this.load(cx);
        }
        this
    }

    /// The page shows again: what was shown last time goes, and it reads again.
    pub(super) fn open(&mut self, cx: &mut Context<Self>) {
        if self.writing {
            return;
        }
        self.settle(None);
        self.load(cx);
    }

    /// Drop every field, history, menu and removed row, and say `note`.
    fn settle(&mut self, note: Option<(Under, &'static str)>) {
        self.field = None;
        self.menu = None;
        self.history = None;
        self.note = note;
        if let Some(book) = &mut self.book {
            book.rules.retain(|r| !r.removed);
            book.memories.retain(|m| !m.removed);
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.reading || !can(Capability::Read, cx) {
            return;
        }
        self.reading = true;
        let answer = store.update(cx, |s, _| s.call(&ListRules {}));
        self._read = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                this.reading = false;
                match answer {
                    Ok(book) => this.install(book),
                    Err(CallError::Api(e))
                        if matches!(
                            e.code,
                            ApiErrorCode::UnknownMethod | ApiErrorCode::Unavailable
                        ) =>
                    {
                        this.book = None;
                        this.unread = Some(UNSERVED);
                    }
                    Err(_) if this.book.is_some() => this.note = Some((Under::Rules, READ_FAILED)),
                    Err(_) => this.unread = Some(READ_FAILED),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn install(&mut self, book: RuleBook) {
        self.unread = None;
        self.history = None;
        self.menu = None;
        // A field whose words the list now shows went through.
        if let Some(f) = &self.field {
            let words = f.input_value.clone();
            let shown = match &f.item {
                None => book.rules.iter().any(|r| r.name == words),
                Some(Item::Rule(id)) => book.rules.iter().all(|r| &r.id != id || r.name == words),
                Some(Item::Memory(id)) => {
                    book.memories.iter().all(|m| &m.id != id || m.text == words)
                }
            };
            if shown {
                self.field = None;
            }
        }
        self.book = Some(book);
    }

    fn rules_shown(&self) -> usize {
        self.book
            .as_ref()
            .map_or(0, |b| b.rules.iter().filter(|r| !r.removed).count())
    }

    fn ready(&self, cx: &App) -> bool {
        !self.writing && can(Capability::Decide, cx)
    }

    fn write(
        &mut self,
        item: Option<Item>,
        answer: impl Future<Output = Result<Answered, CallError>> + 'static,
        cx: &mut Context<Self>,
    ) {
        self.writing = true;
        self.note = None;
        self._write = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                this.writing = false;
                let memory = item.as_ref().is_some_and(Item::memory);
                let under = if memory { Under::Memory } else { Under::Rules };
                let outcome = match answer {
                    Ok(answered) => Outcome::Done(answered),
                    Err(CallError::Api(e)) => match e.code {
                        ApiErrorCode::Conflict => Outcome::Reload(CHANGED),
                        ApiErrorCode::NotFound if memory => Outcome::Reload(MEMORY_GONE),
                        ApiErrorCode::NotFound => Outcome::Reload(RULE_GONE),
                        ApiErrorCode::InvalidParams
                            if matches!(e.details.path.as_deref(), Some("name" | "text"))
                                && this.field.is_some() =>
                        {
                            Outcome::Refused
                        }
                        // Only an add sends what the rule does, so a part's refusal is one.
                        ApiErrorCode::InvalidParams
                            if this.field.as_ref().is_some_and(|f| f.item.is_none())
                                && e.details
                                    .path
                                    .as_deref()
                                    .is_some_and(|p| p == "does" || p.starts_with("does.")) =>
                        {
                            Outcome::RefusedPart
                        }
                        ApiErrorCode::InvalidParams if memory => Outcome::Reload(MEMORY_REFUSED),
                        ApiErrorCode::InvalidParams => Outcome::Reload(RULE_REFUSED),
                        ApiErrorCode::Forbidden => Outcome::Note(NO_DECIDE),
                        _ => Outcome::Lost,
                    },
                    Err(CallError::NotAllowed) => Outcome::Note(NO_DECIDE),
                    Err(_) => Outcome::Lost,
                };
                match outcome {
                    Outcome::Done(answered) => this.answered(answered),
                    Outcome::Reload(note) => {
                        this.settle(Some((under, note)));
                        this.load(cx);
                    }
                    Outcome::Lost => {
                        let field = this.field.take();
                        this.settle(Some((under, LOST)));
                        this.field = field;
                        this.load(cx);
                    }
                    Outcome::Refused => {
                        let shown = this.rules_shown();
                        if let Some(f) = &mut this.field {
                            let full = f.item.is_none() && shown >= MAX_RULES;
                            f.problem = Some(field_problem(&f.input_value, memory, full));
                        }
                    }
                    Outcome::RefusedPart => {
                        if let Some(f) = &mut this.field {
                            f.problem = Some(OLD_DAEMON.to_owned());
                        }
                    }
                    Outcome::Note(note) => this.note = Some((under, note)),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// The changed item takes its place, or the end of Rules when it is new.
    fn answered(&mut self, answered: Answered) {
        let Some(book) = &mut self.book else {
            return;
        };
        match answered {
            Answered::Rule(rule) => {
                if self.history.as_ref().is_some_and(|(id, _)| id == &rule.id) {
                    self.history = None;
                }
                if self
                    .field
                    .as_ref()
                    .is_none_or(|f| f.item.is_none() || f.item == Some(Item::Rule(rule.id.clone())))
                {
                    self.field = None;
                    self.menu = None;
                }
                match book.rules.iter_mut().find(|r| r.id == rule.id) {
                    Some(r) => *r = rule,
                    None => book.rules.push(rule),
                }
            }
            Answered::Memory(memory) => {
                if self
                    .field
                    .as_ref()
                    .is_some_and(|f| f.item == Some(Item::Memory(memory.id.clone())))
                {
                    self.field = None;
                }
                if let Some(m) = book.memories.iter_mut().find(|m| m.id == memory.id) {
                    *m = memory;
                }
            }
        }
    }

    fn rule_call<C>(&mut self, call: C, cx: &mut Context<Self>)
    where
        C: armageddon_proto::local_api::Call<Result = Rule> + 'static,
    {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if !self.ready(cx) {
            return;
        }
        let item = rule_item(&call);
        let answer = store.update(cx, |s, _| s.call(&call));
        self.write(item, async move { answer.await.map(Answered::Rule) }, cx);
    }

    fn memory_call<C>(&mut self, id: MemoryId, call: C, cx: &mut Context<Self>)
    where
        C: armageddon_proto::local_api::Call<Result = Memory> + 'static,
    {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if !self.ready(cx) {
            return;
        }
        let answer = store.update(cx, |s, _| s.call(&call));
        self.write(
            Some(Item::Memory(id)),
            async move { answer.await.map(Answered::Memory) },
            cx,
        );
    }

    fn rule(&self, id: &RuleId) -> Option<&Rule> {
        self.book.as_ref()?.rules.iter().find(|r| &r.id == id)
    }

    fn memory(&self, id: &MemoryId) -> Option<&Memory> {
        self.book.as_ref()?.memories.iter().find(|m| &m.id == id)
    }

    fn toggle(&mut self, id: &RuleId, cx: &mut Context<Self>) {
        let Some(r) = self.rule(id).filter(|r| !r.removed) else {
            return;
        };
        let call = SetRuleEnabled {
            id: r.id.clone(),
            version: r.version,
            enabled: !r.enabled,
        };
        self.rule_call(call, cx);
    }

    fn remove(&mut self, item: &Item, cx: &mut Context<Self>) {
        match item {
            Item::Rule(id) => {
                let Some(r) = self.rule(id).filter(|r| !r.removed) else {
                    return;
                };
                let call = RemoveRule {
                    id: r.id.clone(),
                    version: r.version,
                };
                self.rule_call(call, cx);
            }
            Item::Memory(id) => {
                let Some(m) = self.memory(id).filter(|m| !m.removed) else {
                    return;
                };
                let call = RemoveMemory {
                    id: m.id.clone(),
                    version: m.version,
                };
                self.memory_call(id.clone(), call, cx);
            }
        }
    }

    /// Restores the version before the item's current one: a removed row's Undo, or the
    /// history's.
    fn undo(&mut self, item: &Item, cx: &mut Context<Self>) {
        match item {
            Item::Rule(id) => {
                let Some(r) = self.rule(id) else {
                    return;
                };
                let call = UndoRule {
                    id: r.id.clone(),
                    version: r.version,
                };
                self.rule_call(call, cx);
            }
            Item::Memory(id) => {
                let Some(m) = self.memory(id) else {
                    return;
                };
                let call = UndoMemory {
                    id: m.id.clone(),
                    version: m.version,
                };
                self.memory_call(id.clone(), call, cx);
            }
        }
    }

    /// A field in place, for `item`'s words or (`None`) a new guide rule, its focus in it.
    fn edit(&mut self, item: Option<Item>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        let (value, max) = match &item {
            None => (String::new(), MAX_RULE_NAME_CHARS),
            Some(Item::Rule(id)) => match self.rule(id) {
                Some(r) if editable(r) => (r.name.clone(), MAX_RULE_NAME_CHARS),
                _ => return,
            },
            Some(Item::Memory(id)) => match self.memory(id) {
                Some(m) if !m.removed => (m.text.clone(), MAX_MEMORY_CHARS),
                _ => return,
            },
        };
        let placeholder = if item.is_none() { "Your rule" } else { "" };
        let input = cx.new(|cx| {
            // At most what the wire takes, one line: an edit past it is refused whole.
            let mut s = InputState::new(window, cx)
                .placeholder(placeholder)
                .validate(move |s, _| !s.contains('\n') && s.chars().count() <= max);
            s.set_value(value, window, cx);
            s
        });
        let enter = cx.subscribe(&input, |this, input, e: &InputEvent, cx| match e {
            InputEvent::PressEnter { .. } => {
                let words = input.read(cx).value().to_string();
                this.save(words, cx);
            }
            InputEvent::Change => {
                if let Some(f) = &mut this.field {
                    f.input_value = input.read(cx).value().to_string();
                    f.problem = None;
                }
                cx.notify();
            }
            _ => {}
        });
        let focus = gpui::Focusable::focus_handle(input.read(cx), cx);
        focus.focus(window, cx);
        self.history = None;
        self.menu = None;
        // A fresh add says what it does from the start: guiding all drafts.
        if item.is_none() {
            self.doing = Doing::Drafts(None);
        }
        self.field = Some(Field {
            item,
            input_value: input.read(cx).value().to_string(),
            input,
            problem: None,
            _enter: enter,
        });
        cx.notify();
    }

    /// Enter in a field: its words go, or an empty Add rule closes.
    fn save(&mut self, words: String, cx: &mut Context<Self>) {
        let Some(f) = &self.field else {
            return;
        };
        if !self.ready(cx) {
            return;
        }
        match f.item.clone() {
            None if words.trim().is_empty() => self.cancel(cx),
            None => {
                // What the rule does, as the menu chose it.
                let does = match self.doing.clone() {
                    Doing::Drafts(bridge) => RulePart::Guide { bridge, kind: None },
                    Doing::Never { bridge, target } => RulePart::Never { bridge, target },
                    Doing::Ask {
                        bridge,
                        kind,
                        scope,
                    } => RulePart::Ask {
                        bridge,
                        kind,
                        scope,
                    },
                };
                let call = AddRule {
                    name: words,
                    does,
                    enabled: true,
                };
                if call.check().is_ok() {
                    self.rule_call(call, cx);
                }
            }
            Some(Item::Rule(id)) => {
                let Some(r) = self.rule(&id) else {
                    return;
                };
                if r.name == words {
                    return self.cancel(cx);
                }
                let call = EditRule {
                    id,
                    version: r.version,
                    name: Some(words),
                    does: None,
                };
                if call.check().is_ok() {
                    self.rule_call(call, cx);
                }
            }
            Some(Item::Memory(id)) => {
                let Some(m) = self.memory(&id) else {
                    return;
                };
                if m.text == words {
                    return self.cancel(cx);
                }
                let call = EditMemory {
                    id: id.clone(),
                    version: m.version,
                    text: words,
                };
                if call.check().is_ok() {
                    self.memory_call(id, call, cx);
                }
            }
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.writing {
            return;
        }
        self.field = None;
        self.menu = None;
        cx.notify();
    }

    fn show_history(&mut self, id: &RuleId, cx: &mut Context<Self>) {
        if self.history.as_ref().is_some_and(|(open, _)| open == id) {
            self.history = None;
            cx.notify();
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.writing || !can(Capability::Read, cx) {
            return;
        }
        self.field = None;
        self.menu = None;
        self.history = Some((id.clone(), History::Loading));
        let call = GetRuleHistory { id: id.clone() };
        let answer = store.update(cx, |s, _| s.call(&call));
        let id = id.clone();
        self._history = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                if let Some((open, history)) = &mut this.history
                    && open == &id
                {
                    *history = match answer {
                        Ok(h) if h.check().is_ok() => History::Shown(h),
                        _ => History::Failed,
                    };
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn handle(&mut self, key: String, cx: &App) -> FocusHandle {
        self.focus
            .entry(key)
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }
}

/// Add rule's choices: all drafts, then each connected bridge (enabled, with a hello) that
/// drafts something: an action kind besides `test.echo`.
fn draft_choices(bridges: &[Bridge]) -> Vec<Option<BridgeId>> {
    let drafts = |b: &&Bridge| {
        b.hello.as_ref().is_some_and(|h| {
            h.action_kinds
                .iter()
                .any(|a| a.kind.standard() != Some(StandardActionKind::TestEcho))
        })
    };
    let connected = bridges.iter().filter(|b| b.enabled).filter(drafts);
    std::iter::once(None)
        .chain(connected.map(|b| Some(b.id.clone())))
        .collect()
}

/// A row's hover, which shows its tools.
fn hovering(
    key: String,
    cx: &mut Context<Rules>,
) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    cx.listener(move |this, hovered: &bool, _, cx| {
        if *hovered {
            this.hovered = Some(key.clone());
        } else if this.hovered.as_ref() == Some(&key) {
            this.hovered = None;
        }
        cx.notify();
    })
}

/// A menu page's first row, focused when the page opens.
fn first_of(page: &Menu, this: &mut Rules, window: &mut Window, cx: &mut Context<Rules>) {
    let word = match page {
        Menu::What => "what",
        Menu::Drafts => "drafts",
        Menu::Places => "places",
        Menu::Kinds => "kinds",
        Menu::Scopes(..) => "scopes",
    };
    this.handle(format!("rules-{word}-0"), cx).focus(window, cx);
}

/// Escape alone.
fn is_escape(e: &gpui::KeyDownEvent) -> bool {
    e.keystroke.key == "escape" && !e.keystroke.modifiers.modified()
}

/// The item a rule call is about: none for an add.
fn rule_item<C: serde::Serialize>(call: &C) -> Option<Item> {
    serde_json::to_value(call)
        .ok()?
        .get("id")?
        .as_str()?
        .parse()
        .ok()
        .map(Item::Rule)
}

/// A guide rule's words are the rule: only those are edited here.
fn editable(rule: &Rule) -> bool {
    !rule.removed && matches!(rule.does, RulePart::Guide { .. })
}

fn column() -> gpui::Div {
    v_flex()
        .w_full()
        .max_w(px(860.))
        .mx_auto()
        .px(px(32.))
        .pt(px(12.))
        .pb(px(56.))
}

fn label(words: &'static str, first: bool) -> gpui::Div {
    div()
        .when(!first, |s| s.mt(px(28.)))
        .mb(px(8.))
        .text_size(px(15.))
        .line_height(px(20.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(words)
}

fn selector(s: String) -> impl Fn() -> String + 'static {
    move || s.clone()
}

impl Rules {
    fn note_line(&self, under: Under, cx: &App) -> Option<AnyElement> {
        let (at, words) = self.note?;
        (at == under).then(|| {
            text(12., 400, States::current(cx).failed.foreground.0, words)
                .debug_selector(selector("rules-note".into()))
                .mt(px(8.))
                .mx(px(16.))
                .into_any_element()
        })
    }

    /// Under Rules: why one can't be added, or where suggested ones arrive.
    fn rules_caption(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let line = |words: &'static str| {
            text(12., 400, muted, words)
                .debug_selector(selector("rules-caption".into()))
                .mt(px(8.))
                .mx(px(16.))
                .into_any_element()
        };
        if !can(Capability::Decide, cx) {
            return line(NO_DECIDE);
        }
        if self.rules_shown() >= MAX_RULES {
            return line(FULL);
        }
        let link = cx.theme().link;
        let focus = self.handle("rules-inbox".into(), cx);
        let ring = ui::ring_shown(&focus, window);
        h_flex()
            .debug_selector(selector("rules-caption".into()))
            .mt(px(8.))
            .mx(px(16.))
            .child(text(12., 400, muted, SUGGESTED))
            .child(
                div()
                    .id("rules-inbox")
                    .debug_selector(selector("rules-inbox".into()))
                    .relative()
                    .track_focus(&focus)
                    .cursor_pointer()
                    .rounded(px(4.))
                    .child(text(12., 400, link, INBOX))
                    .when(ring, |s| {
                        s.child(ui::focus_ring_over(4., cx.theme().background, cx))
                    })
                    .on_click(|_, _, cx| crate::app::open_inbox(cx)),
            )
            .into_any_element()
    }

    /// Keep the controls visible. Hover and keyboard focus increase their contrast.
    fn tools(
        &mut self,
        key: &str,
        tools: &[(&'static str, &'static str, Tool)],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let surface = States::current(cx).surface.0;
        let ready = self.ready(cx);
        let handles: Vec<FocusHandle> = tools
            .iter()
            .map(|(name, _, _)| self.handle(format!("{key}-{name}"), cx))
            .collect();
        let shown =
            self.hovered.as_deref() == Some(key) || handles.iter().any(|h| h.is_focused(window));
        let mut row = h_flex().gap(px(4.)).flex_none();
        for ((name, tip, tool), focus) in tools.iter().zip(&handles) {
            let id = format!("{key}-{name}");
            let button = if ready {
                let tool = tool.clone();
                ui::icon_button_sized(
                    SharedString::from(id.clone()),
                    icon_for(name),
                    IconSize::Small,
                    focus,
                    surface,
                    window,
                    cx,
                )
                .tooltip({
                    let tip: &'static str = tip;
                    move |window, cx| gpui_component::tooltip::Tooltip::new(tip).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.tool(&tool, window, cx);
                }))
                .into_any_element()
            } else {
                ui::icon_button_disabled_sized(icon_for(name), IconSize::Small, cx)
                    .into_any_element()
            };
            row = row.child(div().debug_selector(selector(id)).child(button));
        }
        #[cfg(test)]
        if shown {
            self.tools_shown.push(key.to_owned());
        }
        row.when(!shown, |s| s.opacity(0.78)).into_any_element()
    }

    fn tool(&mut self, tool: &Tool, window: &mut Window, cx: &mut Context<Self>) {
        match tool {
            Tool::History(id) => self.show_history(id, cx),
            Tool::Edit(item) => self.edit(Some(item.clone()), window, cx),
            Tool::Delete(item) => self.remove(item, cx),
        }
    }

    /// A field in place of a row's words, with its problem under it.
    fn field_view(&self, f: &Field, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let key = f.item.as_ref().map_or("rules-add".to_owned(), Item::key);
        v_flex()
            .flex_1()
            .min_w_0()
            .debug_selector(selector(format!("{key}-field")))
            // Escape leaves the field, its words unsent. Settings binds no Escape, so the key
            // comes here as it is.
            .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, _, cx| {
                if is_escape(e) {
                    cx.stop_propagation();
                    this.cancel(cx);
                }
            }))
            .child(ui::text_field(
                &f.input,
                false,
                ui::FieldLook {
                    focused: false,
                    problem: f.problem.is_some(),
                    disabled: self.writing,
                },
                None,
                None,
                window,
                cx,
            ))
            .children(
                f.problem
                    .clone()
                    .map(|p| ui::field_problem(p, cx).mt(px(6.))),
            )
    }

    /// A removed row's one control: Undo, which restores it.
    fn undo_button(&mut self, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let key = format!("{}-undo", item.key());
        let focus = self.handle(key.clone(), cx);
        let state = if self.ready(cx) {
            ButtonState::Ready
        } else {
            ButtonState::Disabled
        };
        let item = item.clone();
        div()
            .debug_selector(selector(key.clone()))
            .flex_none()
            .child(
                ui::button(
                    SharedString::from(key),
                    "Undo",
                    ButtonKind::Link,
                    ButtonHeight::Regular,
                    state,
                    cx,
                )
                .track_focus(&focus)
                .on_click(cx.listener(move |this, _, _, cx| this.undo(&item, cx))),
            )
            .into_any_element()
    }

    fn rule_row(
        &mut self,
        rule: &Rule,
        (first, last): (bool, bool),
        bridges: &[Bridge],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (fg, muted, hover) = (theme.foreground, theme.muted_foreground, theme.list_hover);
        let (kind, scope) = match &rule.does {
            RulePart::Hide { bridge, .. } => (
                "Hide",
                bridge
                    .as_ref()
                    .map_or_else(|| "Reviews".to_owned(), |b| bridge_name(b, bridges)),
            ),
            RulePart::Never { bridge, .. } => ("Never", bridge_name(bridge, bridges)),
            RulePart::Ask { bridge, .. } => ("Ask", bridge_name(bridge, bridges)),
            RulePart::Guide { bridge, .. } => (
                "Guide",
                bridge
                    .as_ref()
                    .map_or_else(|| "All drafts".to_owned(), |b| bridge_name(b, bridges)),
            ),
            RulePart::Other => ("Other", String::new()),
        };
        let wide = f32::from(window.viewport_size().width) >= 960.;
        let item = Item::Rule(rule.id.clone());
        let key = item.key();
        let editing = self
            .field
            .as_ref()
            .filter(|f| f.item.as_ref() == Some(&item));
        let words: AnyElement = match editing {
            Some(f) => self.field_view(f, window, cx).into_any_element(),
            None => v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    text(
                        13.,
                        400,
                        if rule.removed { muted } else { fg },
                        visible(&rule.name),
                    )
                    .debug_selector(selector(format!("{key}-name"))),
                )
                .child(
                    text(
                        12.,
                        400,
                        muted,
                        if rule.removed {
                            "Removed".to_owned()
                        } else {
                            if wide {
                                rule_origin(rule)
                            } else {
                                rule_meta(rule, bridges)
                            }
                        },
                    )
                    .debug_selector(selector(format!("{key}-meta")))
                    .mt(px(2.)),
                )
                .into_any_element(),
        };
        let mut row = group_row(first && !wide, cx)
            .id(SharedString::from(key.clone()))
            .debug_selector(selector(key.clone()))
            .hover(move |s| s.bg(hover))
            .on_hover(hovering(key.clone(), cx))
            .when(first, |s| s.rounded_t(px(12.)))
            .when(last, |s| s.rounded_b(px(12.)))
            .when(wide && editing.is_none(), |r| {
                r.child(
                    text(13., 500, fg, kind)
                        .w(px(58.))
                        .debug_selector(selector(format!("{key}-kind"))),
                )
            })
            .child(words)
            .when(wide && editing.is_none(), |r| {
                r.child(text(13., 400, muted, scope).w(px(100.)).truncate())
            });
        if rule.removed {
            row = row.child(self.undo_button(&item, cx));
        } else if editing.is_none() {
            let mut tools = vec![(
                "history",
                "History and undo",
                Tool::History(rule.id.clone()),
            )];
            if editable(rule) {
                tools.push(("edit", "Edit", Tool::Edit(item.clone())));
            }
            tools.push(("delete", "Delete", Tool::Delete(item.clone())));
            let controls = self.tools(&key, &tools, window, cx);
            let focus = self.handle(format!("{key}-switch"), cx);
            let id = rule.id.clone();
            let entity = cx.entity();
            let toggle = ui::switch(
                SharedString::from(format!("{key}-switch")),
                ChoiceAt {
                    on: rule.enabled,
                    choice: if self.ready(cx) {
                        Choice::Ready
                    } else {
                        Choice::Disabled
                    },
                    focus: &focus,
                    surface: States::current(cx).surface.0,
                },
                Box::new(move |_, cx| entity.update(cx, |this, cx| this.toggle(&id, cx))),
                window,
                cx,
            );
            row = row
                .child(
                    div()
                        .debug_selector(selector(format!("{key}-switch")))
                        .child(toggle),
                )
                .child(div().w(px(86.)).flex().justify_end().child(controls));
        }
        let history = self
            .history
            .as_ref()
            .filter(|(id, _)| id == &rule.id)
            .map(|(_, h)| self.history_view(rule, h, cx));
        v_flex().child(row).children(history).into_any_element()
    }

    /// A rule's history, in place under it, newest first, its newest line ending in Undo when
    /// there is a version before it.
    fn history_view(&self, rule: &Rule, history: &History, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let now = Clock::current(cx);
        let tz = jiff::tz::TimeZone::system();
        let key = Item::Rule(rule.id.clone()).key();
        let body = v_flex()
            .debug_selector(selector(format!("{key}-versions")))
            .px(px(16.))
            .pb(px(10.))
            .gap(px(4.));
        match history {
            History::Loading => body.into_any_element(),
            History::Failed => body
                .child(text(12., 400, muted, HISTORY_FAILED))
                .into_any_element(),
            History::Shown(h) => {
                let mut body = body;
                for (n, v) in h.versions.iter().enumerate() {
                    let line = text(12., 400, muted, version_line(v, now, &tz))
                        .debug_selector(selector(format!("{key}-version-{n}")))
                        .min_w_0()
                        .flex_1();
                    let undoable = n == 0 && h.versions.len() + h.more as usize > 1;
                    body = body.child(h_flex().gap(px(8.)).child(line).when(undoable, |s| {
                        s.child(self_undo(&rule.id, self.ready(cx), cx))
                    }));
                }
                if h.more > 0 {
                    body = body.child(text(12., 400, muted, older(h.more)));
                }
                body.into_any_element()
            }
        }
    }

    fn memory_row(
        &mut self,
        memory: &Memory,
        first: bool,
        last: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (fg, muted, hover) = (theme.foreground, theme.muted_foreground, theme.list_hover);
        let item = Item::Memory(memory.id.clone());
        let key = item.key();
        let now = Clock::current(cx);
        let tz = jiff::tz::TimeZone::system();
        let editing = self
            .field
            .as_ref()
            .filter(|f| f.item.as_ref() == Some(&item));
        let meta = if memory.removed {
            Some("Removed".to_owned())
        } else {
            memory_meta(memory, now, &tz)
        };
        let words: AnyElement = match editing {
            Some(f) => self.field_view(f, window, cx).into_any_element(),
            None => v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    text(
                        13.,
                        400,
                        if memory.removed { muted } else { fg },
                        visible(&memory.text),
                    )
                    .debug_selector(selector(format!("{key}-name"))),
                )
                .children(meta.map(|m| {
                    text(12., 400, muted, m)
                        .debug_selector(selector(format!("{key}-meta")))
                        .mt(px(2.))
                }))
                .into_any_element(),
        };
        let mut row = group_row(first, cx)
            .id(SharedString::from(key.clone()))
            .debug_selector(selector(key.clone()))
            .hover(move |s| s.bg(hover))
            .on_hover(hovering(key.clone(), cx))
            .when(first, |s| s.rounded_t(px(12.)))
            .when(last, |s| s.rounded_b(px(12.)))
            .child(words);
        if memory.removed {
            row = row.child(self.undo_button(&item, cx));
        } else if editing.is_none() {
            let tools = [
                ("edit", "Edit", Tool::Edit(item.clone())),
                ("delete", "Delete", Tool::Delete(item.clone())),
            ];
            row = row.child(self.tools(&key, &tools, window, cx));
        }
        row.into_any_element()
    }

    /// The last row of Rules: Add rule, or its field with the drafts menu at its end.
    fn add_row(&mut self, first: bool, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let adding = self.field.as_ref().filter(|f| f.item.is_none());
        let link = cx.theme().link;
        let row = group_row(first, cx)
            .min_h(px(40.))
            .rounded_b(px(12.))
            .debug_selector(selector("rules-add".into()));
        if let Some(f) = adding {
            let field = self.field_view(f, window, cx);
            let menu = self.doing_menu(window, cx);
            return row
                .items_start()
                .child(field)
                .child(menu)
                .into_any_element();
        }
        let focus = self.handle("rules-add-link".into(), cx);
        let ready = self.ready(cx);
        let ring = ui::ring_shown(&focus, window);
        let body = h_flex()
            .relative()
            .debug_selector(selector("rules-add-link".into()))
            .gap(px(12.))
            .rounded(px(6.))
            .child(ui::icon("plus", 16, link))
            .child(text(13., 400, link, "Add rule"));
        let body = if ready {
            body.id("rules-add-link")
                .track_focus(&focus)
                .cursor_pointer()
                .when(ring, |s| {
                    s.child(ui::focus_ring_over(6., States::current(cx).surface.0, cx))
                })
                .on_click(cx.listener(|this, _, window, cx| this.edit(None, window, cx)))
                .into_any_element()
        } else {
            body.opacity(ui::DISABLED_OPACITY).into_any_element()
        };
        row.child(body).into_any_element()
    }

    /// Add rule's drafts: "All drafts", or one connected bridge's. A menu's keys, and Escape
    /// closes it back to its button.
    /// The add menu: what the rule does, then that doing's choices. The button's face is the
    /// chosen machine part as the person reads it; a page's last pick closes the menu back to
    /// its button, and a page that leads to another focuses its first row.
    fn doing_menu(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let bridges = bridges(cx);
        let face = match &self.doing {
            Doing::Drafts(bridge) => drafts(bridge.as_ref(), &bridges),
            Doing::Never { bridge, target } => place_face(bridge, target, &bridges),
            Doing::Ask {
                bridge,
                kind,
                scope,
            } => ask_face(bridge, kind, scope, &bridges),
        };
        let button_focus = self.handle("rules-doing".into(), cx);
        let page = self.menu.clone();
        let theme = cx.theme();
        let ring = ui::ring_shown(&button_focus, window);
        let button = ui::select_box(
            Some(face.into()),
            "",
            ui::FieldLook {
                focused: false,
                problem: false,
                disabled: self.writing,
            },
            cx,
        )
        .min_w(px(140.))
        .id("rules-doing")
        .debug_selector(selector("rules-doing".into()))
        .relative()
        .track_focus(&button_focus)
        .cursor_pointer()
        .when(ring, |s| {
            s.child(ui::focus_ring_over(8., States::current(cx).surface.0, cx))
        })
        .on_click({
            // Opening starts at what the rule does.
            let first = self.handle("rules-what-0".into(), cx);
            cx.listener(move |this, _, window, cx| {
                this.menu = this.menu.is_none().then_some(Menu::What);
                if this.menu.is_some() {
                    first.focus(window, cx);
                }
                cx.notify();
            })
        });
        let mut holder = div().relative().flex_none().child(button);
        if let Some(page) = page.clone() {
            // The page's rows: a title when it helps, then each choice and what picking it does.
            let (title, rows): (Option<&'static str>, Vec<(String, String, Pick)>) = match &page {
                Menu::What => (
                    None,
                    DOINGS
                        .into_iter()
                        .zip([Menu::Drafts, Menu::Places, Menu::Kinds])
                        .enumerate()
                        .map(|(i, (words, page))| {
                            (
                                format!("rules-what-{i}"),
                                words.to_owned(),
                                Pick::Page(page),
                            )
                        })
                        .collect(),
                ),
                Menu::Drafts => (
                    None,
                    draft_choices(&bridges)
                        .into_iter()
                        .enumerate()
                        .map(|(i, bridge)| {
                            (
                                format!("rules-drafts-{i}"),
                                drafts(bridge.as_ref(), &bridges),
                                Pick::Doing(Doing::Drafts(bridge)),
                            )
                        })
                        .collect(),
                ),
                Menu::Places => (
                    Some(CHOOSE_WHERE),
                    place_choices(&bridges)
                        .into_iter()
                        .enumerate()
                        .map(|(i, place)| {
                            (
                                format!("rules-places-{i}"),
                                place.words,
                                Pick::Doing(Doing::Never {
                                    bridge: place.bridge,
                                    target: place.target,
                                }),
                            )
                        })
                        .collect(),
                ),
                Menu::Kinds => (
                    Some(CHOOSE_ACTION),
                    kind_choices(&bridges)
                        .into_iter()
                        .enumerate()
                        .map(|(i, choice)| {
                            (
                                format!("rules-kinds-{i}"),
                                choice.words,
                                Pick::Page(Menu::Scopes(choice.bridge, choice.kind)),
                            )
                        })
                        .collect(),
                ),
                Menu::Scopes(bridge, kind) => (
                    Some(CHOOSE_SCOPE),
                    ask_scopes(bridge, &bridges)
                        .into_iter()
                        .enumerate()
                        .map(|(i, (scope, label))| {
                            (
                                format!("rules-scopes-{i}"),
                                label,
                                Pick::Doing(Doing::Ask {
                                    bridge: bridge.clone(),
                                    kind: kind.clone(),
                                    scope,
                                }),
                            )
                        })
                        .collect(),
                ),
            };
            let keys: Vec<FocusHandle> = rows
                .iter()
                .map(|(key, _, _)| self.handle(key.clone(), cx))
                .collect();
            let back = button_focus.clone();
            let mut panel = v_flex()
                .absolute()
                .top(px(32.))
                .right_0()
                .w(px(180.))
                .p(px(4.))
                .rounded(px(10.))
                .bg(theme.popover)
                .shadow_lg()
                .border_1()
                .border_color(theme.border)
                .occlude()
                .debug_selector(selector("rules-doing-menu".into()))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.menu = None;
                    cx.notify();
                }))
                .on_key_down(cx.listener(move |this, e: &gpui::KeyDownEvent, w, cx| {
                    if ui::menu_key(e, &keys, w, cx) {
                        cx.stop_propagation();
                    } else if is_escape(e) {
                        // Closes the menu back to its button; the field stays.
                        cx.stop_propagation();
                        this.menu = None;
                        back.focus(w, cx);
                        cx.notify();
                    }
                }));
            if let Some(title) = title {
                panel = panel.child(
                    text(13., 600, theme.foreground, title)
                        .px(px(6.))
                        .pb(px(2.))
                        .pt(px(4.)),
                );
            }
            for (key, words, pick) in rows {
                let focus = self.handle(key.clone(), cx);
                let back = button_focus.clone();
                panel = panel.child(
                    h_flex()
                        .id(SharedString::from(key.clone()))
                        .debug_selector(selector(key))
                        .track_focus(&focus)
                        .h(px(28.))
                        .px(px(6.))
                        .rounded(px(6.))
                        .border_2()
                        .border_color(gpui::transparent_black())
                        .focus_visible(|s| s.border_color(theme.ring))
                        .items_center()
                        .hover(|s| s.bg(theme.accent))
                        .child(text(13., 400, theme.popover_foreground, words).truncate())
                        .on_click(cx.listener(move |this, _, w, cx| {
                            match pick.clone() {
                                Pick::Page(page) => {
                                    this.menu = Some(page.clone());
                                    first_of(&page, this, w, cx);
                                }
                                Pick::Doing(doing) => {
                                    this.doing = doing;
                                    this.menu = None;
                                    back.focus(w, cx);
                                }
                            }
                            cx.notify();
                        })),
                );
            }
            // Drawn last, over the rows and Memory below it.
            holder = holder.child(gpui::deferred(panel).with_priority(1));
        }
        holder.into_any_element()
    }
}

/// The history's Undo, for its newest version.
fn self_undo(id: &RuleId, ready: bool, cx: &mut Context<Rules>) -> AnyElement {
    let key = format!("{}-history-undo", Item::Rule(id.clone()).key());
    let item = Item::Rule(id.clone());
    div()
        .debug_selector(selector(key.clone()))
        .flex_none()
        .child(
            ui::button(
                SharedString::from(key),
                "Undo",
                ButtonKind::Link,
                ButtonHeight::Small,
                if ready {
                    ButtonState::Ready
                } else {
                    ButtonState::Disabled
                },
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.undo(&item, cx))),
        )
        .into_any_element()
}

#[derive(Clone)]
enum Tool {
    History(RuleId),
    Edit(Item),
    Delete(Item),
}

fn icon_for(name: &str) -> &'static str {
    match name {
        // Lucide's names for the mock's history and trash-2.
        "history" => "rotate-ccw-clock",
        "edit" => "pencil",
        _ => "trash",
    }
}

impl Render for Rules {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        #[cfg(test)]
        self.tools_shown.clear();
        let root = column().debug_selector(selector("rules-page".into()));
        let Some(book) = self.book.clone() else {
            let words = if let Some(why) = self.unread {
                why
            } else if self.reading {
                LOADING
            } else {
                OFFLINE
            };
            return root.child(
                text(13., 400, muted, words).debug_selector(selector("rules-unread".into())),
            );
        };
        let bridges = bridges(cx);
        let decide = can(Capability::Decide, cx);
        let addable = decide && self.rules_shown() < MAX_RULES;
        let n = book.rules.len();
        let mut rules = group(cx).debug_selector(selector("rules-group".into()));
        if f32::from(window.viewport_size().width) >= 960. && n > 0 {
            rules = rules.child(
                group_row(true, cx)
                    .min_h(px(36.))
                    .py(px(8.))
                    .child(text(12., 500, muted, "Kind").w(px(58.)))
                    .child(text(12., 500, muted, "Rule").flex_1())
                    .child(text(12., 500, muted, "Applies to").w(px(100.)))
                    .child(text(12., 500, muted, "On").w(px(36.)))
                    .child(text(12., 500, muted, "Actions").w(px(86.)).text_right()),
            );
        }
        for (i, rule) in book.rules.iter().enumerate() {
            let ends = (i == 0, i + 1 == n && !addable);
            rules = rules.child(self.rule_row(rule, ends, &bridges, window, cx));
        }
        if addable {
            rules = rules.child(self.add_row(n == 0, window, cx));
        }
        let mut page = root
            .child(label("Rules", true))
            .child(
                text(
                    13.,
                    400,
                    muted,
                    "What agents may bring you, where they may send, and how they write.",
                )
                .mb(px(12.)),
            )
            .child(rules)
            .children(self.note_line(Under::Rules, cx))
            .child(self.rules_caption(window, cx));
        if !book.memories.is_empty() {
            let n = book.memories.len();
            let mut memories = group(cx).debug_selector(selector("memory-group".into()));
            for (i, memory) in book.memories.iter().enumerate() {
                memories = memories.child(self.memory_row(memory, i == 0, i + 1 == n, window, cx));
            }
            page = page
                .child(label("Memory", false))
                .child(text(13., 400, muted, "What agents remember about you.").mb(px(12.)))
                .child(memories)
                .children(self.note_line(Under::Memory, cx));
        }
        page
    }
}
