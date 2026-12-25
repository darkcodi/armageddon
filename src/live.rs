//! Shared desktop UI. Both backends own their records and conversation drafts.
use crate::art::*;
use crate::domain::{
    self, Change, Command, Condition, Connection, GuidelineScope, Id, ModelSettings, Policy,
    Proposal, Settings, Source, State, Status, Waiting,
};
use crate::setup::Step;
use crate::ui::Theme;
use crate::ui::*;
use eframe::egui::*;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

mod bridge;
mod calls;
mod chat;
mod comment;
mod date;
mod discover;
mod events;
mod layout;
mod notes;
mod question;
pub(crate) mod render;
mod review;
mod settings;
mod setup;
mod shape;
mod slack;
pub(crate) mod start;

use bridge::BridgeEdit;
use layout::{Page, dollars, primary, timestamp};

/// The sidebar's width while it shows names, until someone drags its edge.
const SIDE: f32 = 264.;
/// The narrowest a sidebar with names gets, with room for the title and its button.
const SIDE_MIN: f32 = 232.;
/// The widest a sidebar gets, however wide the window.
const SIDE_MAX: f32 = 420.;
/// The sidebar with only icons.
const SIDE_SMALL: f32 = 68.;
/// What the page keeps beside a wide sidebar in a narrow window.
const PAGE_MIN: f32 = 560.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Screen {
    Home,
    New,
    Archive,
    Workspace(Id),
    Chat(Id),
    Agents(Id),
    /// What agents noted in a workstream.
    Notes(Id),
    Attach(Id),
    Wake(Id, Id),
    Events(Option<Id>),
    Queue,
    Review(Id),
    /// The options for a search for the person's work.
    Discover,
    /// The shared review of what a search has found.
    Drafts(Id),
    Bridges,
    Bridge(Id),
    Tools,
    Models,
    Guidelines,
    Guideline(Id),
}

use Screen::*;

impl Screen {
    fn section(self) -> Option<Self> {
        match self {
            Bridges | Bridge(_) => Some(Bridges),
            Tools | Models => Some(self),
            Guidelines | Guideline(_) => Some(Guidelines),
            _ => None,
        }
    }

    fn thread(self) -> Option<Id> {
        match self {
            Chat(id)
            | Attach(id)
            | Agents(id)
            | Notes(id)
            | Events(Some(id))
            | Wake(id, _)
            | Workspace(id) => Some(id),
            _ => None,
        }
    }
}

#[derive(Default)]
struct TextEditState {
    revision: u64,
    body: String,
    /// Which agents it is for, of a guideline that waits.
    scope: Option<GuidelineScope>,
}

#[derive(Default)]
struct Composer {
    text: String,
    events: Vec<Id>,
    sent: Option<Id>,
}

enum Pending {
    Create(Id),
    Rule(Id, Id),
    Connect(Id, Id),
    Disconnect(Id),
}

pub struct Live {
    view: [TextureHandle; 2],
    small: bool,
    /// The width chosen by dragging the sidebar's edge, for when it shows names.
    side: f32,
    screen: Screen,
    workspace: Screen,
    before_new: Screen,
    opened: bool,
    pending: Option<Pending>,
    name: String,
    first: String,
    /// The group of the workstream that the New page starts.
    group: String,
    /// The groups whose workstreams the sidebar hides.
    folded: BTreeSet<String>,
    /// The name of a new group, while the header's choice of groups is open.
    new_group: String,
    folder: String,

    confirm: bool,
    composers: BTreeMap<Id, Composer>,
    edits: BTreeMap<Id, TextEditState>,
    /// Suppress repeated automatic requests while the coordinator catches up.
    requested_diffs: BTreeSet<domain::ReviewTarget>,
    rule: TextEditState,
    rule_name: String,
    rule_scope: GuidelineScope,
    followups: BTreeMap<Id, String>,
    tools: Option<BTreeMap<String, Policy>>,
    models: Option<ModelSettings>,
    bridge: BridgeEdit,
    expanded: Option<Id>,
    batches: BTreeSet<Id>,
    latest_batch: Option<Id>,
    tasks: BTreeSet<Id>,
    /// Chats whose pinned tray is collapsed into a single header bar.
    tray_collapsed: BTreeSet<Id>,
    /// Explicit expand/collapse state for individual pinned approval cards.
    pinned_cards: BTreeMap<Id, bool>,
    /// Inline approved/completed proposal cards explicitly expanded in a chat thread.
    expanded_cards: BTreeSet<Id>,
    /// The calls in an open card whose input shows.
    call_inputs: BTreeSet<Id>,
    /// Last measured height of the pinned tray per chat.
    tray_heights: BTreeMap<Id, f32>,
    /// The turn whose dots stood above the composer last frame.
    working: Option<Id>,
    /// The failed turn that the notice is about, and whether its row could be read.
    told: Option<(Id, bool)>,
    limit: usize,
    /// Events chosen on the Events page, to link or sort together.
    selected: BTreeSet<Id>,
    /// The event last ticked, where a shift-click range starts.
    anchor: Option<Id>,
    /// The bridge whose events the Events page shows, or every bridge's.
    from: Option<Id>,
    /// What a bulk command was sent for, and the notice before it. Clears the selection once done.
    bulk: Option<(Vec<(Id, u64)>, String)>,
    discover: discover::Choices,
    /// The page that a search for the person's work was opened from.
    before: Screen,
    /// The open field for a search on the page of a workstream's events.
    finding: Option<discover::Finding>,
    shape: shape::Shaping,
    wizard: setup::Wizard,
    /// The review that was closed from here last.
    left: Option<Id>,
    naming: Option<Naming>,
    note: Option<notes::NoteEdit>,
}

/// The name of a workstream while its title is a field.
struct Naming {
    stream: Id,
    text: String,
    /// Whether the field has had the focus.
    begun: bool,
    /// Whether this text was sent. If it is refused, the field stays open.
    sent: bool,
}

struct Desktop<'a> {
    v: &'a mut Live,
    s: &'a State,
    send: &'a mut dyn FnMut(Command),
    /// Where this page says why turns ended early.
    reasons: BTreeMap<Id, f32>,
}

fn pending(q: &Proposal) -> bool {
    matches!(q.status, Status::Pending | Status::Countdown(_))
}

impl Live {
    pub fn new(ctx: &Context) -> Self {
        Self {
            view: [false, true]
                .map(|dark| ctx.load_texture("Dusk", landscape(dark), TextureOptions::NEAREST)),
            small: false,
            side: SIDE,
            screen: Home,
            workspace: Home,
            before_new: Home,
            opened: false,
            pending: None,
            name: String::new(),
            first: String::new(),
            group: String::new(),
            folded: BTreeSet::new(),
            new_group: String::new(),
            folder: String::new(),

            confirm: false,
            composers: BTreeMap::new(),
            edits: BTreeMap::new(),
            requested_diffs: BTreeSet::new(),
            rule: TextEditState::default(),
            rule_name: String::new(),
            rule_scope: GuidelineScope::lead_and_subagents(),
            followups: Default::default(),
            tools: None,
            models: None,
            bridge: BridgeEdit::default(),
            expanded: None,
            batches: BTreeSet::new(),
            latest_batch: None,
            tasks: BTreeSet::new(),
            tray_collapsed: BTreeSet::new(),
            pinned_cards: BTreeMap::new(),
            expanded_cards: BTreeSet::new(),
            call_inputs: BTreeSet::new(),
            tray_heights: BTreeMap::new(),
            working: None,
            told: None,
            limit: 100,
            selected: BTreeSet::new(),
            anchor: None,
            from: None,
            bulk: None,
            discover: Default::default(),
            before: Queue,
            finding: None,
            shape: Default::default(),
            wizard: Default::default(),
            left: None,
            naming: None,
            note: None,
        }
    }

    /// How wide the sidebar is in a window this wide.
    fn side_width(&self, window: f32) -> f32 {
        if self.small {
            SIDE_SMALL
        } else {
            self.side.min(window - PAGE_MIN).clamp(SIDE_MIN, SIDE_MAX)
        }
    }

    /// Follow the pointer while the sidebar's edge is dragged. Far enough left, it keeps
    /// only icons; back out, it shows names again.
    fn drag_side(&mut self, x: f32, window: f32) {
        self.small = x < (SIDE_SMALL + SIDE_MIN) / 2.;
        if !self.small {
            self.side = x.min(window - PAGE_MIN).clamp(SIDE_MIN, SIDE_MAX);
        }
    }

    fn go(&mut self, next: Screen) {
        if self.screen == next {
            return;
        }
        if next.section().is_some() && self.screen.section().is_none() {
            self.workspace = self.screen;
        }
        if next == New {
            self.before_new = self.screen;
        }
        let search = |screen| matches!(screen, Discover | Drafts(_));
        if search(next) && !search(self.screen) && self.screen.section().is_none() {
            self.before = self.screen;
        }
        self.discover.asked = false;
        self.finding = None;
        if matches!(self.screen, Bridge(_)) {
            self.bridge.forget_secrets();
        }
        self.screen = next;
        self.requested_diffs.clear();
        self.expanded = None;
        self.limit = 100;
        self.confirm = false;
        self.note = None;
        self.selected.clear();
        self.anchor = None;
        self.from = None;
        self.bulk = None;
    }

    /// The title is a title again once its name is saved.
    fn sync_name(&mut self, s: &State) {
        let Some(naming) = &self.naming else {
            return;
        };
        let w = s.stream(naming.stream).filter(|w| !w.archived);
        if w.is_none_or(|w| naming.sent && w.name == naming.text.trim()) {
            self.naming = None;
        }
    }

    fn sync(&mut self, s: &State) {
        if !self.opened {
            self.opened = true;
            if let Some(stream) = s.streams.iter().find(|stream| !stream.archived) {
                self.go(Chat(stream.id));
            }
        }
        if let Some(batch) = s.batches.last()
            && self.latest_batch != Some(batch.id)
        {
            self.batches.insert(batch.id);
            self.latest_batch = Some(batch.id);
        }
        for (&id, draft) in &mut self.composers {
            if let Some(after) = draft.sent {
                if s.messages
                    .iter()
                    .rev()
                    .take_while(|m| m.id > after)
                    .any(|m| m.stream == id && m.author == "You")
                {
                    *draft = Composer::default();
                } else if !s.notice.is_empty() {
                    draft.sent = None;
                }
            }
        }
        self.edits.retain(|id, edit| {
            !s.proposal(*id).is_some_and(|q| {
                q.revision != edit.revision
                    && q.body == edit.body.trim()
                    && edit.scope.is_none_or(|scope| scope == s.proposed_scope(q))
            })
        });
        self.sync_settings(&s.settings);
        self.sync_bulk(s);
        self.sync_finding(s);
        self.sync_setup(s);
        self.sync_name(s);
        self.sync_note(s);
        let Some(pending) = self.pending.take() else {
            return;
        };
        // Only navigate on a confirmed write, and only if the user is still
        // on the submitting page. A failed command leaves the editor intact.
        match &pending {
            Pending::Create(after) => {
                if let Some(w) = s
                    .streams
                    .iter()
                    .find(|w| w.id > *after && w.name == self.name.trim())
                {
                    self.name.clear();
                    self.first.clear();
                    self.group.clear();
                    if self.screen == New {
                        self.go(Chat(w.id));
                    }
                    return;
                }
            }
            Pending::Rule(id, revision) => {
                let saved = if *id == 0 {
                    s.guidelines.iter().any(|g| {
                        g.id > *revision
                            && g.name == self.rule_name.trim()
                            && g.text == self.rule.body.trim()
                    })
                } else {
                    !s.guidelines
                        .iter()
                        .any(|g| g.id == *id && g.revision == *revision)
                };
                if saved {
                    if self.screen == Guideline(*id) {
                        self.go(Guidelines);
                    }
                    return;
                }
            }
            Pending::Connect(id, revision) => {
                if let Some(c) = s.connections.iter().find(|c| {
                    if *id == 0 || s.connection(*id).is_none() {
                        c.id > *revision
                    } else {
                        c.id == *id && c.revision != *revision
                    }
                }) {
                    if self.screen == Bridge(*id) {
                        self.bridge = BridgeEdit::from_connection(c);
                        if c.builtin().is_none() {
                            self.bridge.tab = bridge::Tab::Settings;
                        }
                        self.go(Bridge(c.id));
                    }
                    return;
                }
            }
            Pending::Disconnect(id) if s.connection(*id).is_none() => {
                if self.screen == Bridge(*id) {
                    self.go(Bridges);
                }
                return;
            }

            _ => {}
        }
        if s.notice.is_empty() {
            self.pending = Some(pending);
        }
    }

    pub fn show(&mut self, ui: &mut Ui, state: &State, send: &mut dyn FnMut(Command)) {
        self.sync(state);
        Desktop {
            v: self,
            s: state,
            send,
            reasons: BTreeMap::new(),
        }
        .show(ui);
    }
}

impl Desktop<'_> {
    fn show(&mut self, ui: &mut Ui) {
        let t = Theme::new(self.s.settings.dark);
        *ui.visuals_mut() = if t.dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        ui.visuals_mut().override_text_color = Some(t.text);
        ui.visuals_mut().selection.bg_fill = t.warm;
        let area = ui.max_rect();
        let (w, h) = (area.width(), area.height());
        let side = self.v.side_width(w);
        let p = &ui.painter().clone();
        p.rect_filled(area, 0, t.bg);
        if self.s.setup.step != Step::Closed {
            self.wizard(ui, &t);
            return;
        }
        self.sidebar(ui, &t, side, h);
        let screen = self.v.screen;
        self.header(ui, &t, side, w);
        t.rule(p, side, 68., w - side);
        let mut top = 69.;
        // The row of a failed turn says what the banner would, while it can be read.
        let failed = self.failed(screen);
        let told = self.v.told.filter(|(id, _)| failed == Some(*id));
        let read = told.map(|(_, read)| read);
        let banner = !self.s.notice.is_empty() && (failed.is_none() || read == Some(false));
        if banner {
            let width = w - side - 160.;
            let galley = paragraph(p, &self.s.notice, width, 14., t.ink);
            let height = (galley.size().y + 22.).clamp(52., 120.);
            let r = rect(side, top, w - side, height);
            p.rect_filled(r, 0, t.warm);
            let notice = rect(side + 25., top + 10., width, height - 18.);
            let mut inner = ui.new_child(UiBuilder::new().max_rect(notice).id_salt("notice"));
            inner.set_clip_rect(notice);
            // The text is only painted, so it would shrink to no width and miss the wheel.
            let scroll = ScrollArea::vertical().auto_shrink(false);
            scroll.show(&mut inner, |ui| {
                ui.painter()
                    .galley(ui.max_rect().min, galley.clone(), t.ink);
                ui.set_min_height(galley.size().y);
            });
            if t.button(
                ui,
                rect(w - 108., r.center().y - 17., 90., 34.),
                "Dismiss",
                None,
                ButtonStyle::Ghost,
            ) {
                (self.send)(Command::ClearNotice);
            }
            top += height;
        }
        if let Drafts(id) = screen {
            let page = rect(side + 1., top, w - side - 1., (h - top).max(1.));
            self.drafts_page(ui, &t, page, id);
            self.side_edge(ui, &t, side, w, h);
            if self.v.screen != screen {
                ui.ctx().request_repaint();
            }
            return;
        }
        let wide = matches!(screen, Events(_) | Wake(_, _));
        let width = if wide {
            (w - side - 60.).min(1140.)
        } else {
            (w - side - 80.).min(756.)
        };
        let x = (w + side - width) / 2.;
        let chat =
            matches!(screen, Chat(id) if id == 0 || self.s.stream(id).is_some_and(|s| !s.archived));
        let composer = match screen {
            Chat(id) if chat => self.composer_height(p, id, width, h - top),
            _ => 0.,
        };
        let composer_top = h - 29. - composer;
        // While the agent of the chat works, its dots stand just above the composer.
        let turn = match screen {
            Chat(id) if chat => self.s.tasks.iter().find(|t| answering(t, id)).map(|t| t.id),
            _ => None,
        };
        let band = if turn.is_some() { WORKING_H } else { 0. };
        if self.v.working != turn {
            // The page changes height; a chat at its end follows on the next frame.
            self.v.working = turn;
            ui.ctx().request_repaint();
        }
        let max_tray =
            ((composer_top - band - top - 120.).max(120.)).min((composer_top - band - top) * 0.66);
        let questions = match screen {
            Chat(id) if chat => self.s.questions(id),
            _ => vec![],
        };
        let pinned_count = if chat && let Chat(id) = screen {
            let approvals = self.s.proposals.iter();
            let approvals = approvals.filter(|q| q.stream == id && q.waiting());
            questions.len() + approvals.count()
        } else {
            0
        };
        let bulk = matches!(screen, Events(_)) && !self.v.selected.is_empty();
        let (end, tray_rect) = if chat
            && pinned_count > 0
            && let Chat(id) = screen
        {
            let collapsed = self.v.tray_collapsed.contains(&id);
            let tray_h = if collapsed {
                40.
            } else {
                let estimate = if pinned_count == 1 {
                    260.
                } else {
                    39. + pinned_count as f32 * 52. + 18.
                };
                self.v
                    .tray_heights
                    .get(&id)
                    .copied()
                    .unwrap_or(estimate)
                    .min(max_tray)
            };
            let tray_bottom = composer_top - 10. - band;
            let tray_top = (tray_bottom - tray_h).max(top + 80.);
            let end = (tray_top - 8.).max(top + 80.);
            (
                end,
                Some(rect(x, tray_top, width, (tray_bottom - tray_top).max(40.))),
            )
        } else {
            if chat && let Chat(id) = screen {
                self.v.tray_heights.remove(&id);
            }
            (
                if chat {
                    composer_top - 12. - band
                } else if bulk {
                    h - 84.
                } else {
                    h
                },
                None,
            )
        };
        let viewport = rect(side + 1., top, w - side - 1., (end - top).max(1.));
        let mut child = ui.new_child(UiBuilder::new().max_rect(viewport).id_salt(screen));
        child.set_clip_rect(viewport);
        let scroll = ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(chat)
            .show(&mut child, |ui| {
                let origin = ui.max_rect().top();
                let mut page = Page {
                    ui,
                    t: &t,
                    x,
                    w: width,
                    y: origin + if wide { 0. } else { 40. },
                };
                let a = &mut page;
                match screen {
                    Home => self.home(a),
                    New => self.create(a),
                    Archive => self.archive(a),
                    Workspace(id) => self.workspace(a, id),
                    Chat(id) => self.thread(a, id),
                    Agents(id) => self.agents(a, id),
                    Notes(id) => self.notes(a, id),
                    Attach(id) => self.attach(a, id),
                    Events(id) => self.events(a, id, None),
                    Wake(id, msg) => self.events(a, Some(id), Some(msg)),
                    Queue => self.queue(a),
                    Review(id) => self.review(a, id),
                    Discover => self.discover(a),
                    // It scrolls only its list, so it is drawn above.
                    Drafts(_) => {}
                    Bridges => self.bridges(a),
                    Bridge(id) => self.bridge(a, id),
                    Tools => self.tools(a),
                    Models => self.models(a),
                    Guidelines => self.guidelines(a),
                    Guideline(id) => self.guideline(a, id),
                }
                a.ui.set_min_height((a.y - origin + 28.).max(1.));
                origin
            });
        if let Some(id) = failed {
            let h = scroll.inner_rect.height();
            let read = self.reasons.get(&id).is_some_and(|y| {
                let y = y - scroll.inner - scroll.state.clamped_offset().y;
                // Newer things push the row up in a chat and down among agents.
                // If it left the other way, the person scrolled on.
                (10.0..h - 10.).contains(&y) || read == Some(true) && chat == (y > h / 2.)
            });
            self.v.told = Some((id, read));
            if read == banner {
                ui.ctx().request_repaint();
            }
        }
        if chat
            && self.v.screen == screen
            && let Chat(id) = screen
        {
            if let Some(r) = tray_rect {
                self.tray(ui, &t, id, &questions, r, max_tray);
            }
            if let Some(turn) = turn {
                self.working(ui, &t, turn, rect(x, composer_top - band, width, band));
            }
            self.composer(
                &mut Page {
                    ui,
                    t: &t,
                    x,
                    w: width,
                    y: composer_top,
                },
                id,
                composer,
            );
        }
        if bulk && self.v.screen == screen {
            self.bulk_bar(ui, &t, rect(x, h - 70., width, 52.));
        }
        let save =
            match screen {
                Tools => settings::actions(ui, &t, w - 28., &mut self.v.tools)
                    .map(Command::ConfigureTools),
                Models => settings::actions(ui, &t, w - 28., &mut self.v.models)
                    .map(Command::ConfigureModels),
                _ => None,
            };
        if let Some(command) = save {
            (self.send)(command);
        }
        // Last, so that the edge wins over the page and the sidebar beside it.
        self.side_edge(ui, &t, side, w, h);
        if self.v.screen != screen {
            ui.ctx().request_repaint();
        }
    }

    /// The sidebar's right edge, which can be dragged to resize it. A double click
    /// brings back the usual width.
    fn side_edge(&mut self, ui: &mut Ui, t: &Theme, side: f32, w: f32, h: f32) {
        let edge = ui
            .interact(
                rect(side - 3., 0., 6., h),
                ui.scope_id().with("sidebar-edge"),
                Sense::click_and_drag(),
            )
            .on_hover_cursor(CursorIcon::ResizeHorizontal);
        if edge.dragged()
            && let Some(pos) = edge.interact_pointer_pos()
        {
            self.v.drag_side(pos.x, w);
        }
        if edge.double_clicked() {
            self.v.small = false;
            self.v.side = SIDE;
        }
        if edge.hovered() || edge.dragged() {
            ui.painter().vline(side, 0.0..=h, (2., t.orange));
        }
        if edge.dragged() || edge.double_clicked() {
            ui.ctx().request_repaint();
        }
    }

    /// The failed turn that the notice is about, if it has a row on this page.
    /// Others may have failed with the same words before, here or elsewhere.
    fn failed(&self, screen: Screen) -> Option<Id> {
        let (Chat(id) | Agents(id)) = screen else {
            return None;
        };
        let tasks = self.s.tasks.iter();
        let last = tasks
            .filter(|t| t.status == "Failed" && t.failure() == self.s.notice)
            .max_by_key(|t| self.s.stands_at(t))?;
        (last.stream == id).then_some(last.id)
    }

    fn header(&mut self, ui: &mut Ui, t: &Theme, side: f32, w: f32) {
        let screen = self.v.screen;
        let stream = self.stream_of(screen);
        let search = matches!(screen, Discover | Drafts(_)) && stream.is_none();
        let title = match screen {
            Home => "Workspace",
            New => "New workstream",
            Archive => "Archived workstreams",
            Queue | Review(_) => "Proposals",
            Events(None) => "Events",
            _ if search => "Discover my work",
            _ if stream == Some(0) => "The Sorting Hat",
            _ if stream.is_some() => stream
                .and_then(|id| self.s.stream(id))
                .map_or("Workstream", |s| &s.name),
            _ => "Settings",
        };
        let mut x = side + 30.;
        let back = match stream {
            Some(id) => Some(Chat(id)),
            None => search.then_some(self.v.before),
        };
        if let Some(back) = back
            && !matches!(screen, Chat(_))
        {
            if t.button(
                ui,
                rect(side + 15., 17., 34., 34.),
                "",
                Some(Icon::Back),
                ButtonStyle::Ghost,
            ) {
                self.v.go(back);
            }
            x += 29.;
        }
        let p = ui.painter();
        let mut end = w - 25.;
        if let Some(id) = stream {
            if id == 0 {
                end = self.sorting_status(ui, t, w) - 6.;
            } else {
                let settings = rect(end - 34., 17., 34., 34.);
                let hit = ui
                    .interact(
                        settings,
                        ui.scope_id().with("workspace-settings"),
                        Sense::click(),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text("Workstream settings");
                if screen == Workspace(id) {
                    p.rect_filled(settings, RADIUS_MD, t.side);
                } else if hit.hovered() || hit.has_focus() {
                    p.rect_filled(settings, RADIUS_MD, t.hover);
                }
                if hit.has_focus() {
                    p.rect_stroke(settings, RADIUS_MD, (1.5, t.orange), StrokeKind::Inside);
                }
                icon(p, Icon::Settings, settings.center(), 18., t.muted);
                if hit.clicked() {
                    if screen == Workspace(id) {
                        self.v.go(Chat(id));
                    } else if let Some(s) = self.s.stream(id) {
                        self.v.folder = s.folder.clone();
                        self.v.go(Workspace(id));
                    }
                }
                end -= 46.;
                let pages = [
                    (Notes(id), Icon::Notes, "Notes", self.s.notes(id).count()),
                    (
                        Agents(id),
                        Icon::Agents,
                        "Agents",
                        self.s.tasks.iter().filter(|task| task.stream == id).count(),
                    ),
                    (
                        Events(Some(id)),
                        Icon::Events,
                        "Events",
                        self.s
                            .events
                            .iter()
                            .filter(|e| e.links.contains(&id))
                            .count(),
                    ),
                ];
                let badge =
                    |count: usize| (measure(p, &count.to_string(), 12., "M") + 10.).max(20.);
                let named = |name| measure(p, name, 14., "M") + 8.;
                let all = pages
                    .iter()
                    .map(|(_, _, name, count)| 46. + named(name) + badge(*count));
                // In a narrow window the workstream's own name needs the room.
                let short = end - all.sum::<f32>() - x < 240.;
                for (next, glyph, name, count) in pages {
                    let text = count.to_string();
                    let size = badge(count);
                    let right_pad = 8.;
                    let name_w = if short { 0. } else { named(name) };
                    let button_w = 32. + name_w + size + right_pad;
                    let r = rect(end - button_w, 16., button_w, BTN_MD);
                    if t.hit(ui, r, glyph.key()) {
                        self.v.go(if screen == next { Chat(id) } else { next });
                    }
                    if screen == next {
                        p.rect_filled(r, RADIUS_MD, t.side);
                    }
                    icon(p, glyph, pos2(r.left() + 17., 34.), 17., t.muted);
                    if short {
                        ui.interact(r, ui.scope_id().with((glyph.key(), "tip")), Sense::hover())
                            .on_hover_text(name);
                    } else {
                        label(p, r.left() + 32., 34., name, 14., "M", t.ink);
                    }
                    let badge_left = r.right() - right_pad - size;
                    p.rect_filled(rect(badge_left, 24., size, 20.), RADIUS_SM, t.hover);
                    p.text(
                        pos2(badge_left + size / 2., 34.),
                        Align2::CENTER_CENTER,
                        text,
                        font(12., "M"),
                        t.muted,
                    );
                    end = r.left() - 6.;
                }
            }
        }
        if let Events(stream) = screen {
            end = self.bridge_filter(ui, t, end, stream);
        }
        // One that is open has a row of its own on the page.
        if screen == Queue && !self.s.connections.is_empty() && self.open_work().is_none() {
            let name = "Discover my work";
            let width = measure(ui.painter(), name, 14., "M") + 32.;
            let r = rect(end - width, 16., width, BTN_MD);
            if t.button(ui, r, name, None, ButtonStyle::Ghost) {
                self.discover_work();
            }
            end = r.left();
        }
        if let Some(id) = stream {
            end = self.spent(ui, t, x, end, id);
        }
        self.save_left_name(stream);
        let named = stream.and_then(|id| self.s.stream(id));
        if let Some(w) = named.filter(|w| !w.archived) {
            self.name(ui, t, w, x, end - 10.);
            return;
        }
        let p = ui.painter();
        fit(p, x, 34., title, end - x - 10., 19., "B", t.text);
    }

    /// What a workstream or the Sorting Hat has cost, left of what else is in the header. Returns
    /// where it begins.
    fn spent(&self, ui: &Ui, t: &Theme, x: f32, end: f32, stream: Id) -> f32 {
        let spent = self.s.spent(stream);
        let text = dollars(spent);
        let p = ui.painter();
        let width = measure(p, &text, 14., "M");
        let r = rect(end - 10. - width, 16., width, BTN_MD);
        // In a narrow window the name and its group need the room.
        let group = self.s.stream(stream).map(|w| group_width(p, &w.group));
        let title = group.map_or(160., |chip| 120. + chip);
        if spent <= 0. || r.left() - x < title {
            return end;
        }
        label(p, r.left(), 34., &text, 14., "M", t.muted);
        ui.interact(r, ui.scope_id().with("spent"), Sense::hover())
            .on_hover_text("Cost so far");
        r.left() - 6.
    }

    /// The name of a workstream, which a click turns into a field.
    fn name(&mut self, ui: &mut Ui, t: &Theme, w: &domain::Workspace, x: f32, end: f32) {
        if self.v.naming.is_some() {
            self.name_field(ui, t, rect(x - 9., 16., end - x + 9., 36.));
            return;
        }
        let p = ui.painter();
        let chip = group_width(p, &w.group);
        let width = measure(p, &w.name, 19., "B").min(end - x - 30. - chip);
        let r = rect(x - 6., 19., width + 36., 30.);
        let hit = ui
            .interact(r, ui.scope_id().with(("name", w.id)), Sense::click())
            .on_hover_cursor(CursorIcon::Text)
            .on_hover_text("Rename");
        if hit.has_focus() {
            p.rect_stroke(r, RADIUS_SM, (1.5, t.orange), StrokeKind::Inside);
        }
        fit(p, x, 34., &w.name, width + 1., 19., "B", t.text);
        if hit.hovered() || hit.has_focus() {
            icon(p, Icon::Edit, pos2(r.right() - 14., 34.), 15., t.subtle);
        }
        if hit.clicked() {
            self.v.naming = Some(Naming {
                stream: w.id,
                text: w.name.clone(),
                begun: false,
                sent: false,
            });
            ui.ctx().request_repaint();
        }
        self.group_picker(ui, t, w, r.right() + 4., end);
    }

    /// The group of a workstream, which a click lets the person choose: one that others are in, a
    /// new one or none.
    fn group_picker(&mut self, ui: &mut Ui, t: &Theme, w: &domain::Workspace, x: f32, end: f32) {
        let p = ui.painter().clone();
        let width = group_width(&p, &w.group);
        if x + width > end {
            return;
        }
        let grouped = !w.group.is_empty();
        let r = rect(x, 20., width, 28.);
        let tip = if grouped {
            "Move to another group"
        } else {
            "Move to a group"
        };
        let response = ui
            .interact(r, ui.scope_id().with(("group", w.id)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(tip);
        let popup = Popup::from_toggle_button_response(&response).align(RectAlign::BOTTOM_START);
        if response.hovered() || response.has_focus() || popup.is_open() {
            p.rect_filled(r, RADIUS_MD, t.hover);
        }
        if response.has_focus() {
            p.rect_stroke(r, RADIUS_MD, (1.5, t.orange), StrokeKind::Inside);
        } else if grouped {
            p.rect_stroke(r, RADIUS_MD, (1., t.line), StrokeKind::Inside);
        }
        if grouped {
            let cy = r.center().y;
            icon(&p, Icon::Folder, pos2(r.left() + 15., cy), 14., t.muted);
            fit(
                &p,
                r.left() + 28.,
                cy,
                &w.group,
                width - 38.,
                13.,
                "M",
                t.muted,
            );
        } else {
            icon(&p, Icon::Folder, r.center(), 16., t.subtle);
        }
        let frame = Frame::popup(ui.style())
            .inner_margin(6)
            .fill(t.pop)
            .stroke((1., t.line))
            .corner_radius(RADIUS_LG);
        let mut chosen = None;
        let groups = self.s.groups();
        let new_group = &mut self.v.new_group;
        let popup = popup.close_behavior(PopupCloseBehavior::CloseOnClickOutside);
        popup.width(264.).frame(frame).show(|ui| {
            ui.set_width(252.);
            ui.spacing_mut().item_spacing.y = 0.;
            ScrollArea::vertical().max_height(240.).show(ui, |ui| {
                let rows = groups.iter().map(|g| (*g, Icon::Folder));
                let none = grouped.then_some(("No group", Icon::Unlink));
                for (i, (name, glyph)) in rows.chain(none).enumerate() {
                    let (_, r) = ui.allocate_space(vec2(252., BTN_MD));
                    if t.hit(ui, r, &format!("group-{}-{i}", w.id)) {
                        let ungroup = grouped && i == groups.len();
                        chosen = Some(if ungroup { "" } else { name }.to_owned());
                    }
                    let cy = r.center().y;
                    icon(ui.painter(), glyph, pos2(r.left() + 18., cy), 15., t.muted);
                    fit(
                        ui.painter(),
                        r.left() + 36.,
                        cy,
                        name,
                        180.,
                        14.,
                        "M",
                        t.ink,
                    );
                    if name == w.group && i < groups.len() {
                        icon(
                            ui.painter(),
                            Icon::Check,
                            pos2(r.right() - 18., cy),
                            15.,
                            t.orange,
                        );
                    }
                }
            });
            let (_, r) = ui.allocate_space(vec2(252., 46.));
            let r = r.shrink2(vec2(0., 4.));
            ui.painter()
                .rect(r, RADIUS_MD, t.bg, (1., t.line), StrokeKind::Inside);
            let inside = rect(r.left() + 12., r.top() + 9., r.width() - 24., 20.);
            let key = format!("new-group-{}", w.id);
            let field = t.editor(ui, inside, &key, new_group, "New group", false);
            if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                let name = new_group.trim();
                if !name.is_empty() {
                    chosen = Some(name.to_owned());
                }
            }
            if chosen.is_some() {
                ui.close();
            }
        });
        if let Some(group) = chosen {
            self.v.new_group.clear();
            if group != w.group {
                (self.send)(Command::Group(w.id, group));
            }
        }
    }

    /// A workstream that is dragged in the sidebar moves to the group that it is dropped on.
    fn drag_to_group(
        &mut self,
        ui: &Ui,
        t: &Theme,
        w: f32,
        stream: &domain::Workspace,
        zones: &[(&str, Rect)],
        mark: layers::ShapeIdx,
    ) {
        let Some(pos) = ui.input(|i| i.pointer.interact_pos()) else {
            return;
        };
        let over = |r: &Rect| (0. ..w).contains(&pos.x) && r.y_range().contains(pos.y);
        let mut others = zones.iter().filter(|(group, _)| *group != stream.group);
        let target = others.find(|(_, r)| over(r));
        if let Some(moved) = let_go(ui) {
            if let Some((group, _)) = target.filter(|_| moved) {
                (self.send)(Command::Group(stream.id, (*group).to_owned()));
            }
            return;
        }
        if let Some((_, r)) = target {
            // Behind the rows, and its edge in front of the one that is open.
            let p = ui.painter();
            p.set(mark, Shape::rect_filled(*r, RADIUS_MD, t.hover));
            p.rect_stroke(*r, RADIUS_MD, (1.5, t.orange), StrokeKind::Inside);
        }
        carried(ui, t, pos, &stream.name, Some(stream.id));
    }

    /// A group that is dragged in the sidebar moves to the line that shows between two others,
    /// above them or below them.
    fn drag_group(
        &mut self,
        ui: &Ui,
        t: &Theme,
        w: f32,
        name: &str,
        groups: &[(&str, Rect)],
        list: Rangef,
    ) {
        let Some(pos) = ui.input(|i| i.pointer.interact_pos()) else {
            return;
        };
        let Some(own) = groups.iter().position(|(group, _)| *group == name) else {
            return;
        };
        let seen = groups.iter().enumerate().map(|(i, (_, r))| (i, *r));
        let mut seen = seen.filter(|(_, r)| r.is_positive());
        // Beyond the first or the last one is as good as on it.
        let near = seen.clone().find(|(_, r)| pos.y < r.bottom());
        let near = near.or_else(|| seen.next_back());
        let inside = (0. ..w).contains(&pos.x) && list.contains(pos.y);
        // The one that it goes before, and the line there.
        let target = near.filter(|(i, _)| inside && *i != own).map(|(i, r)| {
            // Next to its own place there is only the far side to go to.
            let above = i + 1 == own || (i != own + 1 && pos.y < r.center().y);
            if above {
                (i, r.top() - 3.)
            } else {
                (i + 1, r.bottom() + 3.)
            }
        });
        if let Some(moved) = let_go(ui) {
            if let Some((next, _)) = target.filter(|_| moved) {
                let before = groups.get(next).map(|(group, _)| (*group).to_owned());
                (self.send)(Command::MoveGroup(name.to_owned(), before));
            }
            return;
        }
        if let Some((_, y)) = target {
            let y = y.min(list.max - 1.);
            ui.painter().hline(17.0..=w - 17., y, (2., t.orange));
        }
        carried(ui, t, pos, name, None);
    }

    /// Enter and a click elsewhere save the name, Escape doesn't.
    fn name_field(&mut self, ui: &mut Ui, t: &Theme, r: Rect) {
        let Some(naming) = &mut self.v.naming else {
            return;
        };
        let p = ui.painter().clone();
        p.rect_filled(r, RADIUS_MD, t.bg);
        let inside = rect(r.left() + 9., r.top() + 9., r.width() - 18., 20.);
        let key = format!("name-{}", naming.stream);
        let field = t.editor(ui, inside, &key, &mut naming.text, "Name", false);
        if !naming.begun {
            naming.begun = true;
            field.request_focus();
        }
        p.rect_stroke(r, RADIUS_MD, (1.5, t.orange), StrokeKind::Inside);
        if field.changed() || field.gained_focus() {
            naming.sent = false;
        }
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            self.v.naming = None;
        } else if field.lost_focus() {
            self.save_name();
        }
    }

    /// A click in the sidebar opens another page before the field has noticed that it lost the
    /// focus.
    fn save_left_name(&mut self, shown: Option<Id>) {
        let naming = self.v.naming.as_ref();
        if naming.is_some_and(|naming| Some(naming.stream) != shown) {
            self.save_name();
            self.v.naming = None;
        }
    }

    fn save_name(&mut self) {
        let Some(naming) = self.v.naming.as_mut().filter(|n| !n.sent) else {
            return;
        };
        let name = naming.text.trim();
        let same = self.s.stream(naming.stream).is_none_or(|w| w.name == name);
        if name.is_empty() || same {
            self.v.naming = None;
            return;
        }
        let command = Command::Rename(naming.stream, name.into());
        naming.sent = true;
        (self.send)(command);
    }

    fn sidebar(&mut self, ui: &mut Ui, t: &Theme, w: f32, h: f32) {
        let p = &ui.painter().clone();
        let full = w > 100.;
        p.rect_filled(rect(0., 0., w, h), 0, t.side);
        if full {
            logo(p, pos2(34., 34.), 1.7, t.dark);
            let title = label(
                p,
                56.,
                34.,
                "Armageddon",
                if self.s.demo { 16. } else { 18. },
                "B",
                t.text,
            );
            // Only while it clears the button that narrows the sidebar.
            let demo = 167_f32.max(56. + title + 8.);
            if self.s.demo && demo + measure(p, "Demo", 13., "B") < w - 55. {
                label(p, demo, 34., "Demo", 13., "B", t.orange);
            }
            if ui
                .interact(
                    rect(14., 12., 180., 44.),
                    ui.scope_id().with("home"),
                    Sense::click(),
                )
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
            {
                self.v.go(Home);
            }
        }
        if t.button(
            ui,
            rect(w - 51., 17., 34., 34.),
            "",
            Some(Icon::Sidebar),
            ButtonStyle::Ghost,
        ) {
            self.v.small = !self.v.small;
        }
        let screen = self.v.screen;
        let thread = self.stream_of(screen);
        let state = self.s;
        let waiting = state.waiting();
        let count = waiting.len();
        let running: BTreeSet<Id> = state
            .tasks
            .iter()
            .filter(|t| t.working() && main_agent(t))
            .map(|t| t.stream)
            .collect();
        let troubles: Vec<_> = state
            .connections
            .iter()
            .filter(|c| state.troubled.contains(&c.id))
            .filter_map(|c| Some((c, bridge::trouble(c)?)))
            .collect();
        for (next, name, glyph, cy, selected) in [
            (
                Queue,
                "Proposals",
                Some(Icon::Queue),
                92.,
                matches!(screen, Queue | Review(_) | Discover | Drafts(_)) && thread.is_none(),
            ),
            (
                Events(None),
                "Events",
                Some(Icon::Events),
                133.,
                screen == Events(None),
            ),
            (Chat(0), "The Sorting Hat", None, 174., thread == Some(0)),
        ] {
            let hat_waiting = next == Chat(0) && waiting.iter().any(|item| item.stream() == 0);
            let hat_running = next == Chat(0) && running.contains(&0);
            if nav(
                ui,
                t,
                w,
                cy,
                NavRow {
                    name,
                    glyph,
                    selected,
                    stream: None,
                    running: hat_running,
                    waiting: hat_waiting,
                },
            ) {
                self.v.go(next);
            }
            if next == Queue && count > 0 {
                if full {
                    let text = count.to_string();
                    let size = (measure(p, &text, 13., "B") + 12.).max(23.);
                    p.rect_filled(rect(w - 23. - size, cy - 11., size, 22.), RADIUS_MD, t.warm);
                    p.text(
                        pos2(w - 23. - size / 2., cy),
                        Align2::CENTER_CENTER,
                        text,
                        font(13., "B"),
                        t.orange,
                    );
                } else {
                    p.circle_filled(pos2(47., cy - 9.), 3., t.orange);
                }
            }
            if hat_waiting {
                let (at, radius) = if full {
                    (pos2(w - 25., cy), 3.5)
                } else {
                    (pos2(47., cy - 9.), 3.)
                };
                p.circle_filled(at, radius, t.orange);
            }
        }
        let section = screen.section();
        let heading = if section.is_some() {
            "Settings"
        } else {
            "Workstreams"
        };
        let mark = p.add(Shape::Noop);
        if full {
            label(p, 24., 231., heading, 13., "M", t.subtle);
        }
        if section.is_none()
            && t.button(
                ui,
                rect(w - 50., 215., BTN_SM, BTN_SM),
                "",
                Some(Icon::Plus),
                ButtonStyle::Ghost,
            )
        {
            self.v.go(New);
        }
        let archive = self.s.streams.iter().any(|s| s.archived);
        let listed = listed(state, &self.v.folded, &waiting, thread);
        let sections = [
            (Bridges, "Bridges", Icon::Plug, !troubles.is_empty()),
            (Tools, "MCP & Tools", Icon::Code, self.v.tools.is_some()),
            (
                Models,
                "Models & Sessions",
                Icon::Agents,
                self.v.models.is_some(),
            ),
            (Guidelines, "Guidelines", Icon::Guideline, false),
        ];
        let height = if section.is_some() {
            sections.len() as f32 * 42.
        } else {
            let rows = listed.iter().map(|row| match row {
                Listed::Stream(_) => 42.,
                Listed::Group(..) => GROUP_ROW,
            });
            rows.sum::<f32>() + if archive { 42. } else { 0. }
        };
        let lines = if !full || section.is_some() {
            0
        } else if troubles.len() > 2 {
            1
        } else {
            troubles.len()
        };
        let floor = h - 64. - 34. * lines as f32;
        let area = rect(0., 252., w, height.min(floor - 252.).max(1.));
        let dragged = DragAndDrop::payload::<Dragged>(ui.ctx()).filter(|_| section.is_none());
        let dragged = dragged.as_deref();
        let faded = |w: &domain::Workspace| match dragged {
            Some(Dragged::Stream(id)) => w.id == *id,
            Some(Dragged::Group(name)) => w.group == *name,
            None => false,
        };
        // Each group and where it is in view. The first is for no group, with the list's heading.
        let mut zones = vec![("", rect(13., 213., w - 26., 36.))];
        let mut list = ui.new_child(UiBuilder::new().max_rect(area).id_salt(heading));
        list.set_clip_rect(area);
        // The rows are only painted, so it would shrink to no width and miss the wheel.
        let scroll = ScrollArea::vertical().auto_shrink(false);
        scroll.show(&mut list, |ui| {
            let mut cy = ui.max_rect().top() + 21.;
            ui.set_min_height(height);
            if let Some(active) = section {
                for (s, name, glyph, dirty) in sections {
                    if nav(
                        ui,
                        t,
                        w,
                        cy,
                        NavRow {
                            name,
                            glyph: Some(glyph),
                            selected: active == s,
                            stream: None,
                            running: false,
                            waiting: dirty,
                        },
                    ) {
                        self.v.go(s);
                    }
                    if dirty {
                        let (at, r) = if full {
                            (pos2(w - 25., cy), 3.5)
                        } else {
                            (pos2(47., cy - 9.), 3.)
                        };
                        ui.painter().circle_filled(at, r, t.orange);
                    }
                    cy += 42.;
                }
                return;
            }
            if dragged.is_some() && height > area.height() {
                scroll_at_edge(ui, area);
            }
            for row in &listed {
                let stream = match *row {
                    Listed::Stream(stream) => stream,
                    Listed::Group(name, count, folded, waits) => {
                        let at = cy - 4.;
                        zones.push((name, Rect::NOTHING));
                        cover(&mut zones, rect(13., at - 14., w - 26., 28.), area);
                        let opacity = ui.opacity();
                        if matches!(dragged, Some(Dragged::Group(group)) if group == name) {
                            ui.multiply_opacity(0.4);
                        }
                        if group_heading(ui, t, w, at, (name, count), folded) {
                            if folded {
                                self.v.folded.remove(name);
                            } else {
                                self.v.folded.insert(name.to_owned());
                            }
                        }
                        if folded && waits {
                            let (dot, r) = if full { (w - 25., 3.5) } else { (47., 3.) };
                            ui.painter().circle_filled(pos2(dot, at), r, t.orange);
                        }
                        ui.set_opacity(opacity);
                        cy += GROUP_ROW;
                        continue;
                    }
                };
                let id = stream.id;
                cover(&mut zones, rect(13., cy - 19., w - 26., 38.), area);
                let opacity = ui.opacity();
                if faded(stream) {
                    ui.multiply_opacity(0.4);
                }
                let stream_waiting = waiting.iter().any(|item| item.stream() == id);
                let stream_running = running.contains(&id);
                if nav(
                    ui,
                    t,
                    w,
                    cy,
                    NavRow {
                        name: &stream.name,
                        glyph: None,
                        selected: thread == Some(id),
                        stream: Some(id),
                        running: stream_running,
                        waiting: stream_waiting,
                    },
                ) {
                    self.v.go(Chat(id));
                }
                if stream_waiting {
                    let (at, r) = if full {
                        (pos2(w - 25., cy), 3.5)
                    } else {
                        (pos2(47., cy - 9.), 3.)
                    };
                    ui.painter().circle_filled(at, r, t.orange);
                }
                ui.set_opacity(opacity);
                cy += 42.;
            }
            if archive
                && nav(
                    ui,
                    t,
                    w,
                    cy,
                    NavRow {
                        name: "Archived",
                        glyph: Some(Icon::Archive),
                        selected: screen == Archive,
                        stream: None,
                        running: false,
                        waiting: false,
                    },
                )
            {
                self.v.go(Archive);
            }
        });
        match dragged {
            Some(Dragged::Stream(id)) => {
                if let Some(stream) = state.stream(*id) {
                    self.drag_to_group(ui, t, w, stream, &zones, mark);
                }
            }
            Some(Dragged::Group(name)) => {
                self.drag_group(ui, t, w, name, &zones[1..], Rangef::new(213., floor));
            }
            None => {}
        }
        if full && floor - area.bottom() > 90. {
            let height = (floor - area.bottom() - 6.).min(176.);
            p.image(
                self.v.view[t.dark as usize].id(),
                rect(0., floor - height, w, height),
                rect(0., 0., 1., 1.),
                Color32::WHITE,
            );
        }
        for (i, (c, (before, after))) in troubles.iter().take(lines).enumerate() {
            let cy = floor + 34. * i as f32 + 23.;
            let all = lines < troubles.len();
            let text = if all {
                format!("{} bridges need attention", troubles.len())
            } else {
                format!("{before}{}{after}", c.name)
            };
            let r = rect(13., cy - 16., w - 26., BTN_SM);
            let line = ui
                .interact(r, ui.scope_id().with(("trouble", i)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            if line.hovered() || line.has_focus() {
                p.rect_filled(r, RADIUS_MD, t.hover);
            }
            p.circle_filled(pos2(34., cy), 3.5, t.danger);
            // Cut a long name, never the problem.
            let mut shown = text.clone();
            let mut keep = c.name.chars().count();
            while !all && keep > 0 {
                let over = measure(p, &shown, 14., "R") - (w - 72.);
                if over <= 0. {
                    break;
                }
                keep = keep.saturating_sub((over / 14.).ceil() as usize);
                let name: String = c.name.chars().take(keep).collect();
                shown = format!("{before}{}…{after}", name.trim_end());
            }
            fit(p, 56., cy, &shown, w - 72., 14., "R", t.muted);
            if line.on_hover_text(text).clicked() {
                if all {
                    self.v.go(Bridges);
                } else {
                    self.open_bridge(c);
                }
            }
        }
        if full && lines > 0 {
            t.rule(p, 13., h - 56., w - 26.);
        }
        let (glyph, name) = if section.is_some() {
            (Icon::Back, "Back to workspace")
        } else {
            (Icon::Settings, "Settings")
        };
        if nav(
            ui,
            t,
            if full { w - 46. } else { w },
            h - 31.,
            NavRow {
                name,
                glyph: Some(glyph),
                selected: false,
                stream: None,
                running: false,
                waiting: false,
            },
        ) {
            self.v.go(if section.is_some() {
                self.v.workspace
            } else {
                Bridges
            });
        }
        if !full && section.is_none() && !troubles.is_empty() {
            p.circle_filled(pos2(47., h - 40.), 3., t.danger);
        }
        if full
            && t.button(
                ui,
                rect(w - 51., h - 48., 34., 34.),
                "",
                Some(if t.dark { Icon::Sun } else { Icon::Moon }),
                ButtonStyle::Ghost,
            )
        {
            (self.send)(Command::SetDark(!t.dark));
        }
        p.vline(w, 0.0..=h, (1., t.line));
    }

    fn home(&mut self, a: &mut Page) {
        let t = a.t;
        let mid = a.x + a.w / 2.;
        a.y += a.ui.clip_rect().height() * 0.30;
        for (i, dx) in [(2, -73.), (0, 0.), (1, 73.)] {
            sprite(
                a.ui.painter(),
                i,
                pos2(mid + dx, a.y + if i == 0 { 0. } else { 8. }),
                if i == 0 { 5. } else { 3.5 },
                t.dark,
            );
        }
        a.y += 71.;
        a.hero(
            "Welcome to Armageddon",
            "Start a conversation with Lead or connect a source for incoming events.",
        );
        if t.button(
            a.ui,
            rect(mid - 183., a.y, 188., BTN_LG),
            "Create workstream",
            Some(Icon::Plus),
            ButtonStyle::Primary,
        ) {
            self.v.go(New);
        }
        if t.button(
            a.ui,
            rect(mid + 16., a.y, 167., BTN_LG),
            "Connect bridge",
            Some(Icon::Plug),
            ButtonStyle::Secondary,
        ) {
            self.v.go(Bridges);
        }
        a.y += 65.;
        if !self.s.connections.is_empty() {
            let name = "Discover my work";
            let left = mid - measure(a.ui.painter(), name, 14., "M") / 2.;
            if t.ghost_button(a.ui, left, a.y - 5., BTN_MD, name, None) {
                self.discover_work();
            }
            a.y += 50.;
        }
    }

    fn create(&mut self, a: &mut Page) {
        if a.back("Cancel") {
            self.v.go(self.v.before_new);
        }
        a.heading(
            "Start a workstream",
            "A dedicated Lead follows the conversation and linked events.",
        );
        a.field(
            "Name",
            &mut self.v.name,
            "e.g. Investigate slow builds",
            46.,
        );
        a.field(
            "First message  ·  Optional",
            &mut self.v.first,
            "What should Lead work on?",
            118.,
        );
        a.field(
            "Group  ·  Optional",
            &mut self.v.group,
            "e.g. Payments",
            46.,
        );
        self.group_choices(a);
        if a.action(
            "Create workstream",
            Some(Icon::Plus),
            primary(!self.v.name.trim().is_empty() && self.v.pending.is_none()),
        ) {
            self.v.pending = Some(Pending::Create(self.s.streams.last().map_or(0, |s| s.id)));
            (self.send)(Command::Create {
                name: self.v.name.trim().into(),
                first: self.v.first.trim().into(),
                group: self.v.group.trim().into(),
            });
        }
        a.y += 55.;
    }

    /// The groups that there are, for the New page. A click puts one in the field.
    fn group_choices(&mut self, a: &mut Page) {
        let (t, p) = (a.t, a.ui.painter().clone());
        let mut x = a.x;
        let y = a.y - 12.;
        for g in self.s.groups() {
            let width = measure(&p, g, 13., "M").min(160.) + 38.;
            if x + width > a.end() {
                break;
            }
            let r = rect(x, y, width, 28.);
            if t.hit(a.ui, r, &format!("pick-group-{g}")) {
                self.v.group = g.to_owned();
            }
            let chosen = self.v.group.trim() == g;
            let edge = if chosen { t.orange } else { t.line };
            p.rect_stroke(r, RADIUS_MD, (1., edge), StrokeKind::Inside);
            icon(&p, Icon::Folder, pos2(x + 15., r.center().y), 14., t.muted);
            let color = if chosen { t.text } else { t.muted };
            fit(&p, x + 28., r.center().y, g, width - 36., 13., "M", color);
            x += width + 8.;
        }
        if x > a.x {
            a.y += 34.;
        }
    }

    fn archive(&mut self, a: &mut Page) {
        a.heading(
            "Archived",
            "Conversations and linked events are still available here.",
        );
        for s in self.s.streams.iter().filter(|s| s.archived) {
            if a.row(
                &format!("archive-{}", s.id),
                Icon::Archive,
                &s.name,
                &s.folder,
                "Open conversation",
                a.t.muted,
            ) {
                self.v.go(Chat(s.id));
            }
        }
    }
}

struct NavRow<'a> {
    name: &'a str,
    glyph: Option<Icon>,
    selected: bool,
    stream: Option<Id>,
    running: bool,
    waiting: bool,
}

/// Height of the strip above the composer where the dots of a working agent go.
const WORKING_H: f32 = 36.;

/// A turn of the agent that answers in its chat: the Sorting Hat's or Lead's.
fn main_agent(t: &domain::Task) -> bool {
    if t.stream == 0 {
        matches!(t.role.as_str(), "Hat" | "Sort")
    } else {
        t.role == "Lead"
    }
}

/// The turn that answers in this chat right now. Its dots stand above the composer, not in a row.
fn answering(t: &domain::Task, stream: Id) -> bool {
    t.stream == stream && t.review.is_none() && t.working() && main_agent(t)
}

/// How wide the group of a workstream is beside its name in the header.
fn group_width(p: &Painter, group: &str) -> f32 {
    if group.is_empty() {
        30.
    } else {
        measure(p, group, 13., "M").min(160.) + 40.
    }
}

/// A row of the sidebar's list of workstreams.
enum Listed<'a> {
    Stream(&'a domain::Workspace),
    /// A group's name, how many workstreams it has, whether they are hidden and whether one waits.
    Group(&'a str, usize, bool, bool),
}

const GROUP_ROW: f32 = 34.;

/// The active workstreams for the sidebar: those in no group, and then each group with its own. A
/// hidden group shows only the workstream that is open.
fn listed<'a>(
    s: &'a State,
    folded: &BTreeSet<String>,
    waiting: &[Waiting],
    open: Option<Id>,
) -> Vec<Listed<'a>> {
    let active: Vec<&domain::Workspace> = s.streams.iter().filter(|w| !w.archived).collect();
    let loose = active.iter().filter(|w| w.group.is_empty());
    let mut rows: Vec<_> = loose.map(|w| Listed::Stream(w)).collect();
    for group in s.groups() {
        let hidden = folded.contains(group);
        let streams: Vec<_> = active.iter().filter(|w| w.group == group).collect();
        let waits = streams
            .iter()
            .any(|w| waiting.iter().any(|item| item.stream() == w.id));
        rows.push(Listed::Group(group, streams.len(), hidden, waits));
        let shown = streams
            .into_iter()
            .filter(|w| !hidden || open == Some(w.id));
        rows.extend(shown.map(|w| Listed::Stream(w)));
    }
    rows
}

/// What is dragged in the sidebar: a workstream, or a group by its name.
enum Dragged {
    Stream(Id),
    Group(String),
}

/// Once the pointer lets go of what is dragged, whether it was a drag. A click that slipped onto
/// the row beside it is still a click.
fn let_go(ui: &Ui) -> Option<bool> {
    ui.input(|i| {
        let pointer = &i.pointer;
        let moved = pointer.is_decidedly_dragging();
        pointer.any_released().then_some(moved)
    })
}

/// Shows what is dragged beside the pointer: a workstream with its character, or a group.
fn carried(ui: &Ui, t: &Theme, pos: Pos2, name: &str, stream: Option<Id>) {
    let layer = LayerId::new(Order::Tooltip, ui.scope_id().with("dragged"));
    let p = ui.ctx().layer_painter(layer);
    let width = measure(&p, name, 14., "M").min(200.);
    let r = rect(pos.x + 10., pos.y + 8., width + 50., 34.);
    p.rect(r, RADIUS_MD, t.pop, (1., t.line), StrokeKind::Inside);
    let cy = r.center().y;
    let at = pos2(r.left() + 19., cy);
    if let Some(id) = stream {
        sprite(&p, id as usize, at, 1.4, t.dark);
    } else {
        icon(&p, Icon::Folder, at, 17., t.ink);
    }
    let left = r.left() + 37.;
    fit(&p, left, cy, name, width + 1., 14., "M", t.text);
    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
}

/// Adds a row to the last of the groups, as far as it is in view.
fn cover(zones: &mut [(&str, Rect)], row: Rect, area: Rect) {
    let seen = row.intersect(area);
    if let Some((_, zone)) = zones.last_mut().filter(|_| seen.is_positive()) {
        *zone = zone.union(seen);
    }
}

/// Scrolls the list while something is dragged near its top or bottom, where the wheel does
/// nothing.
fn scroll_at_edge(ui: &Ui, area: Rect) {
    let (pos, dt) = ui.input(|i| (i.pointer.interact_pos(), i.stable_dt.min(0.1)));
    let Some(pos) = pos.filter(|pos| area.x_range().contains(pos.x)) else {
        return;
    };
    let near = |edge: f32| (pos.y - edge).abs() < 32.;
    let way = if near(area.top()) {
        1.
    } else if near(area.bottom()) {
        -1.
    } else {
        return;
    };
    ui.scroll_with_delta_animation(vec2(0., way * 480. * dt), style::ScrollAnimation::none());
    ui.ctx().request_repaint();
}

/// The heading of a group in the sidebar: its name and how many workstreams it has. A click hides
/// them or shows them again, and a drag moves the group.
fn group_heading(
    ui: &Ui,
    t: &Theme,
    w: f32,
    cy: f32,
    (name, count): (&str, usize),
    folded: bool,
) -> bool {
    let p = ui.painter();
    let full = w > 100.;
    let r = rect(13., cy - 14., w - 26., 28.);
    let row = ui
        .interact(
            r,
            ui.scope_id().with(("group", name)),
            Sense::click_and_drag(),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    if row.drag_started_by(PointerButton::Primary) {
        DragAndDrop::set_payload(ui.ctx(), Dragged::Group(name.to_owned()));
    }
    if row.hovered() || row.has_focus() {
        p.rect_filled(r, RADIUS_MD, t.hover);
    }
    if row.has_focus() {
        p.rect_stroke(r, RADIUS_MD, (1.5, t.orange), StrokeKind::Inside);
    }
    if full {
        let glyph = if folded { Icon::Arrow } else { Icon::Down };
        icon(p, glyph, pos2(r.left() + 13., cy), 13., t.subtle);
        // A long name is cut, so that the number still shows, clear of the dot.
        let left = r.left() + 28.;
        let number = count.to_string();
        let room = w - 84. - measure(p, &number, 13., "R");
        fit(p, left, cy, name, room, 13., "M", t.subtle);
        let end = left + measure(p, name, 13., "M").min(room);
        label(p, end + 7., cy, &number, 13., "R", t.subtle);
    } else {
        p.hline(r.left() + 8.0..=r.right() - 8., cy, (1., t.line));
    }
    let does = if folded { "Show" } else { "Hide" };
    let s = if count == 1 { "" } else { "s" };
    let tip = format!("{name} · {does} {count} workstream{s}");
    row.on_hover_text(tip).clicked()
}

fn thinking_dots(
    ui: &Ui,
    p: &Painter,
    center: Pos2,
    spacing: f32,
    radius: f32,
    amplitude: f32,
    color: Color32,
) {
    let time = ui.input(|i| i.time);
    for i in 0..3 {
        let u = ((time + 0.36 - i as f64 * 0.18).rem_euclid(1.2) / 1.2) as f32;
        let wave = if u < 0.6 {
            (u / 0.6 * std::f32::consts::PI).sin()
        } else {
            0.0
        };
        let x = center.x + (i as f32 - 1.0) * spacing;
        let y = center.y - amplitude * wave;
        let alpha = 0.35 + 0.65 * wave;
        p.circle_filled(pos2(x, y), radius, color.gamma_multiply(alpha));
    }
    ui.ctx().request_repaint_after(Duration::from_millis(50));
}

fn nav(ui: &Ui, t: &Theme, w: f32, cy: f32, item: NavRow<'_>) -> bool {
    let p = ui.painter();
    let full = w > 100.;
    let r = rect(13., cy - 19., w - 26., 38.);
    let key = item.glyph.map(Icon::key).unwrap_or("hat");
    let sense = if item.stream.is_some() {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let row = ui
        .interact(r, ui.scope_id().with((key, item.stream)), sense)
        .on_hover_cursor(CursorIcon::PointingHand);
    if let Some(id) = item.stream
        && row.drag_started_by(PointerButton::Primary)
    {
        DragAndDrop::set_payload(ui.ctx(), Dragged::Stream(id));
    }
    if item.selected {
        t.box_at(p, r, RADIUS_MD);
    } else if row.hovered() || row.has_focus() {
        p.rect_filled(r, RADIUS_MD, t.hover);
    }
    let compact_running = !full && item.running;
    let at = pos2(34., if compact_running { cy - 3.5 } else { cy });
    if let Some(id) = item.stream {
        sprite(
            p,
            id as usize,
            at,
            if compact_running { 1.5 } else { 1.7 },
            t.dark,
        );
    } else if let Some(glyph) = item.glyph {
        icon(p, glyph, at, 19., t.ink);
    } else {
        sorting_hat(p, at, if compact_running { 1.35 } else { 1.6 }, t.dark);
    }
    if full {
        let max_w = if item.running && item.waiting {
            w - 116.
        } else if item.stream.is_some() || item.running || item.waiting {
            w - 98.
        } else {
            w - 72.
        };
        fit(
            p,
            56.,
            cy,
            item.name,
            max_w,
            15.,
            if item.selected || item.stream.is_none() {
                "M"
            } else {
                "R"
            },
            if item.selected { t.text } else { t.ink },
        );
        if item.running {
            let cx = if item.waiting { w - 43. } else { w - 28. };
            thinking_dots(ui, p, pos2(cx, cy), 5., 1.6, 2.4, t.muted);
        }
    } else if item.running {
        thinking_dots(ui, p, pos2(34., cy + 11.), 4.5, 1.25, 1.8, t.muted);
    }
    let tip = if item.running {
        if item.stream.is_some() {
            format!("{} · Lead running", item.name)
        } else {
            format!("{} · Running", item.name)
        }
    } else {
        item.name.to_owned()
    };
    row.on_hover_text(tip).clicked()
}

#[cfg(test)]
pub(crate) mod tests;
