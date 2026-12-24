//! The setup of a new profile, and the same again from Settings, in the whole window. The
//! coordinator knows which page comes next, so this only shows the one that it is at and says what
//! the person does there. A typed token stays in its form, and goes with it.
use super::*;
use crate::{
    discovery::{Discovery, Goal, Stage},
    history::{Lookback, Progress},
    setup::{Move, Setup, confirmed},
};
use bridge::{Host, bridge_detail, connection_status, glance};
use discover::{Choices, Chosen};
use shape::{Leave, centered, listed, number, summary};

/// The bar at the top, with the way back and the way out.
const BAR: f32 = 64.;
/// How wide a form is, and the room around the button below it.
const FORM: f32 = 600.;
const FOOT: f32 = 22.;
const TILE: Vec2 = vec2(236., 64.);
const GAP: f32 = 12.;
/// How long to wait for the answer to a move before the next one goes out anyway.
const ANSWER: f64 = 1.;

/// What the person does on a page before it is sent.
#[derive(Default)]
pub(super) struct Wizard {
    /// The page that all of this is about: the step, and the service that is being connected.
    page: (Step, Option<Source>),
    chosen: Vec<Source>,
    form: Option<BridgeEdit>,
    /// The settings of a service that has connected are open.
    changing: bool,
    tried: Option<Tried>,
    choices: Choices,
    /// The choices that the coordinator has been told.
    noted: (Vec<Id>, Lookback),
    moved: Option<(Setup, String, f64)>,
    /// The first workstream that the setup has made, to open at its end.
    first: Option<Id>,
}

/// An attempt to connect. The coordinator has taken it once the connection has another revision.
struct Tried {
    revision: Option<u64>,
    /// The notice that there was before. Another one means that it was refused.
    notice: String,
    at: f64,
    /// It has worked, and the next page is on its way.
    done: bool,
}

/// How the connection of a service stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stand {
    New,
    Trying,
    Connected,
    Paused,
    OtherAccount,
    /// With its settings at hand, to change them.
    Refused,
    /// It doesn't answer, so there is nothing to change either.
    Away,
}

fn stand(c: Option<&Connection>) -> Stand {
    let Some(c) = c else {
        return Stand::New;
    };
    match c.condition(domain::now()) {
        Condition::OtherAccount => return Stand::OtherAccount,
        Condition::Paused | Condition::Reconnect => return Stand::Paused,
        _ => {}
    }
    let wire = c.wire.as_deref();
    let edited = wire.is_some_and(|w| w.edited);
    if confirmed(c) && !edited {
        return Stand::Connected;
    }
    let online = wire.is_some_and(|w| w.online);
    let loaded = wire.is_some_and(|w| w.settings.is_some());
    // The bridge has said nothing yet about the settings that it has now.
    let waits = matches!(
        c.status.as_str(),
        "Starting bridge…"
            | "Saving settings…"
            | "Settings saved"
            | "Restart required"
            | "Restarting bridge…"
            | "Ready"
    );
    if waits || online && !loaded && c.status != "Could not read bridge settings" {
        Stand::Trying
    } else if online && loaded {
        Stand::Refused
    } else {
        Stand::Away
    }
}

/// What a bridge says about its trouble, without the words that the coordinator puts before that.
fn words(c: &Connection) -> &str {
    let said = c.status.split_once(" · ").map(|(_, said)| said.trim());
    said.filter(|said| !said.is_empty()).unwrap_or(&c.status)
}

impl Wizard {
    /// Starts over for another page. That also drops what was typed.
    fn turn_to(&mut self, s: &Setup) {
        let page = (s.step, s.tool());
        if self.page == page {
            return;
        }
        *self = Self {
            page,
            chosen: s.tools.clone(),
            choices: Choices::kept(s),
            noted: (s.without.clone(), s.back),
            first: self.first,
            ..Default::default()
        };
    }

    /// Whether an attempt from this page has no answer yet.
    fn follow(&mut self, c: Option<&Connection>, stand: Stand, notice: &str, now: f64) -> bool {
        let Some(tried) = &self.tried else {
            if stand == Stand::Trying {
                // Also one from before the app was closed goes on by itself.
                self.tried = Some(Tried {
                    revision: None,
                    notice: String::new(),
                    at: now,
                    done: false,
                });
            }
            return stand == Stand::Trying;
        };
        if c.map(|c| c.revision) == tried.revision {
            let refused = !notice.is_empty() && (notice != tried.notice || now > tried.at + ANSWER);
            if refused {
                self.tried = None;
            }
            return !refused;
        }
        if !matches!(stand, Stand::Trying | Stand::Connected) {
            self.tried = None;
        }
        stand == Stand::Trying
    }
}

impl Live {
    /// The window goes on at the first workstream that the setup has made, or else where it was.
    pub(super) fn sync_setup(&mut self, s: &State) {
        let step = s.setup.step;
        if step == Step::Finished {
            let review = s.setup.review.and_then(|id| s.discovery(id));
            self.wizard.first = review.and_then(|d| first_stream(s, d));
        } else if step == Step::Closed && self.wizard.page.0 != Step::Closed {
            let first = std::mem::take(&mut self.wizard).first;
            if let Some(id) = first.filter(|id| s.stream(*id).is_some_and(|w| !w.archived)) {
                self.go(Chat(id));
            }
        }
    }
}

#[cfg(test)]
impl Live {
    pub(super) fn wizard_form(&self) -> Option<&BridgeEdit> {
        self.wizard.form.as_ref()
    }
}

/// The first new workstream of a review, or else the first that it has added to.
fn first_stream(s: &State, d: &Discovery) -> Option<Id> {
    let streams = d.drafts.iter().filter_map(|draft| match draft.goal {
        Goal::Stream(id) => s.stream(id).filter(|w| !w.archived).map(|w| w.id),
        _ => None,
    });
    let streams: Vec<_> = streams.collect();
    let new = streams.iter().find(|id| **id > d.id);
    new.or(streams.first()).copied()
}

/// A page in the middle of `r`, which scrolls when the window is too low for it. Returns where it
/// ends, and what `draw` does.
pub(super) fn page<R>(
    ui: &mut Ui,
    t: &Theme,
    r: Rect,
    width: f32,
    draw: impl FnOnce(&mut Page) -> R,
) -> (f32, R) {
    let mut child = ui.new_child(UiBuilder::new().max_rect(r).id_salt("setup-page"));
    child.set_clip_rect(r);
    let width = width.min(r.width() - 80.);
    let out = ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(&mut child, |ui| {
            let top = ui.max_rect().top();
            let x = r.center().x - width / 2.;
            let mut a = Page {
                ui,
                t,
                x,
                y: top,
                w: width,
            };
            let out = draw(&mut a);
            let height = a.y - top;
            a.ui.set_min_height(height);
            out
        });
    (r.top() + out.content_size.y, out.inner)
}

fn title(a: &mut Page, text: &str) {
    let at = pos2(a.x + a.w / 2., a.y);
    let (middle, font) = (Align2::CENTER_CENTER, font(23., "B"));
    a.ui.painter().text(at, middle, text, font, a.t.text);
    a.y += 30.;
}

fn words_below(a: &mut Page, text: &str, color: Color32) {
    let p = a.ui.painter().clone();
    let text = visible(&p, text, false);
    let (x, w) = (a.x + a.w / 2., a.w.min(480.));
    a.y = centered(&p, x, a.y, w, &text, 15., color) + 8.;
}

/// The one action of a page, in its middle. Enter does the same.
fn act(a: &mut Page, name: &str, style: ButtonStyle, enter: bool) -> bool {
    let width = a.action_width(name, None).max(176.);
    let r = rect(a.x + (a.w - width) / 2., a.y, width, BTN_LG);
    a.y += BTN_LG;
    let hit = a.t.button(a.ui, r, name, None, style);
    hit || enter && style == ButtonStyle::Primary
}

/// A quiet way on, below the action.
fn quiet(a: &mut Page, name: &str) -> bool {
    a.y += 8.;
    let width = a.action_width(name, None);
    let r = rect(a.x + (a.w - width) / 2., a.y, width, BTN_MD);
    a.y += BTN_MD;
    a.t.button(a.ui, r, name, None, ButtonStyle::Ghost)
}

impl Desktop<'_> {
    pub(super) fn wizard(&mut self, ui: &mut Ui, t: &Theme) {
        let area = ui.max_rect();
        let setup = &self.s.setup;
        self.v.wizard.turn_to(setup);
        // Each page starts at its top.
        let key = (setup.step as u8, setup.at);
        let ui = &mut ui.new_child(UiBuilder::new().max_rect(area).id_salt(key));
        // Whatever has the focus, or a list that is open, comes first.
        let free = ui.memory(|m| m.focused().is_none()) && !Popup::is_any_open(ui.ctx());
        let enter = free && pressed(ui);
        let r = Rect::from_min_max(pos2(area.left(), area.top() + BAR), area.max);
        match setup.step {
            Step::Closed => return,
            Step::Welcome => self.welcome(ui, t, r, enter),
            Step::Tools => self.services(ui, t, r, enter),
            Step::Connect => self.connect(ui, t, r, enter),
            Step::Discover => self.find_work(ui, t, r, enter),
            Step::Review => self.drafts_of_setup(ui, t, r),
            Step::Finished => self.finished(ui, t, r, enter),
        }
        self.bar(ui, t, area);
    }

    /// Goes to another page, or out. A second click before the coordinator has answered does
    /// nothing, or it would be meant for the next page.
    fn move_to(&mut self, ui: &Ui, m: Move) {
        let now = ui.input(|i| i.time);
        let (s, w) = (self.s, &mut self.v.wizard);
        let waits = |(setup, notice, at): &(Setup, String, f64)| {
            *setup == s.setup && *notice == s.notice && now < at + ANSWER
        };
        if w.moved.as_ref().is_some_and(waits) {
            return;
        }
        w.moved = Some((s.setup.clone(), s.notice.clone(), now));
        if let Some(form) = &mut w.form {
            form.forget_secrets();
        }
        (self.send)(Command::Setup(m));
    }

    /// The way back, the way out and the theme, above each page. The page itself comes first for
    /// the keyboard.
    fn bar(&mut self, ui: &mut Ui, t: &Theme, area: Rect) {
        let s = self.s;
        let (left, right, cy) = (area.left(), area.right(), area.top() + 34.);
        if self.has_back() {
            let r = rect(left + 17., cy - 17., 34., 34.);
            if t.button(ui, r, "", Some(Icon::Back), ButtonStyle::Ghost) {
                self.move_to(ui, Move::Back);
            }
        }
        if s.setup.tool().is_some() && s.setup.tools.len() > 1 {
            let text = format!("Step {} of {}", s.setup.at + 1, s.setup.tools.len());
            let (at, middle) = (pos2(area.center().x, cy), Align2::CENTER_CENTER);
            ui.painter().text(at, middle, text, font(14., "R"), t.muted);
        }
        // The page to discover work has a way out of its own.
        if s.setup.open() && s.setup.step != Step::Discover {
            let name = "Skip setup";
            let width = measure(ui.painter(), name, 14., "M") + 24.;
            let r = rect(right - 57. - width, cy - 17., width, 34.);
            if t.button(ui, r, name, None, ButtonStyle::Ghost) {
                self.move_to(ui, Move::Skip);
            }
        }
        let glyph = if t.dark { Icon::Sun } else { Icon::Moon };
        let r = rect(right - 51., cy - 17., 34., 34.);
        if t.button(ui, r, "", Some(glyph), ButtonStyle::Ghost) {
            (self.send)(Command::SetDark(!t.dark));
        }
    }

    fn has_back(&self) -> bool {
        let setup = &self.s.setup;
        match setup.step {
            Step::Tools => setup.holding,
            Step::Connect | Step::Discover => true,
            // A search that runs or has failed has its own way back to the options.
            Step::Review => setup
                .review
                .and_then(|id| self.s.discovery(id))
                .is_some_and(|d| d.stage == Stage::Ready || !d.drafts.is_empty()),
            _ => false,
        }
    }

    /// What the coordinator has refused, at the top of the page. Returns what is left of it.
    fn told(&mut self, ui: &mut Ui, t: &Theme, mut r: Rect) -> Rect {
        if self.s.notice.is_empty() {
            return r;
        }
        let p = &ui.painter().clone();
        let (width, close) = ((r.width() - 80.).min(FORM), 84.);
        let text = visible(p, &self.s.notice, false);
        let text = paragraph(p, &text, width - close - 28., 14., t.ink);
        let height = (text.size().y + 22.).clamp(48., 130.);
        let shown = rect(r.center().x - width / 2., r.top(), width, height);
        p.rect_filled(shown, RADIUS_LG, t.warm);
        let y = shown.top() + ((height - text.size().y) / 2.).max(11.);
        p.with_clip_rect(shown.shrink(4.))
            .galley(pos2(shown.left() + 16., y), text.clone(), t.ink);
        let button = rect(shown.right() - close - 7., shown.top() + 7., close, 34.);
        if t.button(ui, button, "Dismiss", None, ButtonStyle::Ghost) {
            (self.send)(Command::ClearNotice);
        }
        r.min.y = shown.bottom() + 8.;
        r
    }

    fn welcome(&mut self, ui: &mut Ui, t: &Theme, r: Rect, enter: bool) {
        let r = self.told(ui, t, r);
        let (_, start) = page(ui, t, r, FORM, |a| {
            a.y += r.height() * 0.25;
            let mid = a.x + a.w / 2.;
            for (i, dx) in [(2, -92.), (0, 0.), (1, 92.)] {
                let (dy, unit) = if i == 0 { (0., 6.2) } else { (10., 4.4) };
                sprite(a.ui.painter(), i, pos2(mid + dx, a.y + dy), unit, t.dark);
            }
            a.y += 88.;
            let (at, middle) = (pos2(mid, a.y), Align2::CENTER_CENTER);
            let name = "Welcome to Armageddon";
            a.ui.painter()
                .text(at, middle, name, font(30., "B"), t.text);
            a.y += 32.;
            let lines = "Connect the tools you use every day\nand pick up where you left off.";
            a.y = centered(a.ui.painter(), mid, a.y, a.w, lines, 17., t.muted) + 30.;
            act(a, "Get started", ButtonStyle::Primary, enter)
        });
        if start {
            self.move_to(ui, Move::To(Step::Tools));
        }
    }

    fn services(&mut self, ui: &mut Ui, t: &Theme, r: Rect, enter: bool) {
        let r = self.told(ui, t, r);
        let s = self.s;
        let connected = |source| {
            let c = s.setup.connection(source);
            c.and_then(|id| s.connection(id)).is_some_and(confirmed)
        };
        let mut chosen = std::mem::take(&mut self.v.wizard.chosen);
        let (_, go) = page(ui, t, r, 2. * TILE.x + GAP, |a| {
            a.y += r.height() * 0.17;
            title(a, "Where do you work?");
            a.y += 10.;
            let top = a.y;
            for (i, source) in Source::BUILT_INS.into_iter().enumerate() {
                let at = vec2((i % 2) as f32, (i / 2) as f32) * (TILE + vec2(GAP, GAP));
                let r = Rect::from_min_size(pos2(a.x, top) + at, TILE);
                a.y = r.bottom();
                let on = chosen.contains(&source);
                let known = connected(source);
                if tile(a, r, source, if known { None } else { Some(on) }) {
                    if on {
                        chosen.retain(|s| *s != source);
                    } else {
                        chosen.push(source);
                    }
                }
            }
            a.y += 32.;
            let any = !chosen.is_empty() || s.connections.iter().any(|c| c.enabled);
            let (name, style) = if any {
                ("Continue", ButtonStyle::Primary)
            } else {
                ("Connect later", ButtonStyle::Secondary)
            };
            let hit = act(a, name, style, enter);
            a.y += 24.;
            hit.then_some(any)
        });
        self.v.wizard.chosen.clone_from(&chosen);
        match go {
            Some(true) => self.move_to(ui, Move::Choose(chosen)),
            Some(false) => self.move_to(ui, Move::Skip),
            None => {}
        }
    }

    fn connect(&mut self, ui: &mut Ui, t: &Theme, r: Rect, enter: bool) {
        let s = self.s;
        let Some(source) = s.setup.tool() else {
            return;
        };
        let c = s.setup.connection(source).and_then(|id| s.connection(id));
        let stand = stand(c);
        let w = &mut self.v.wizard;
        let now = ui.input(|i| i.time);
        let mut trying = w.follow(c, stand, &s.notice, now);
        w.changing &= c.is_some();
        if stand == Stand::Connected && !trying {
            let next = w.tried.as_mut().map(|tried| {
                let new = !std::mem::replace(&mut tried.done, true);
                if new {
                    tried.at = now;
                }
                (new, now < tried.at + ANSWER)
            });
            if next.is_some() || !w.changing {
                w.form = None;
            }
            if let Some((new, waits)) = next {
                trying = waits;
                if new {
                    self.move_to(ui, Move::Next);
                    ui.ctx()
                        .request_repaint_after(Duration::from_secs_f64(ANSWER));
                } else if !waits {
                    w.tried = None;
                    w.changing = false;
                }
            }
        }
        match (stand, c) {
            _ if trying => {
                let r = self.told(ui, t, r);
                let (_, skip) = page(ui, t, r, FORM, |a| {
                    emblem(a, r, source);
                    title(a, &format!("Connecting to {}", source.name()));
                    let at = pos2(a.x + a.w / 2., a.y + 6.);
                    thinking_dots(a.ui, a.ui.painter(), at, 9., 2.6, 3.4, t.muted);
                    a.y += 30.;
                    quiet(a, &format!("Skip {}", source.name()))
                });
                if skip {
                    self.move_to(ui, Move::Pass);
                }
            }
            (Stand::Connected, Some(c)) if !self.v.wizard.changing => {
                self.connected(ui, t, r, source, c, enter);
            }
            (Stand::Paused | Stand::OtherAccount | Stand::Away, Some(c)) => {
                self.stuck(ui, t, r, source, c, stand, enter);
            }
            _ => self.form(ui, t, r, source, c, enter),
        }
    }

    /// The form of a service. It scrolls, and what is wrong shows beside its button.
    fn form(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        r: Rect,
        source: Source,
        c: Option<&Connection>,
        enter: bool,
    ) {
        let (s, w) = (self.s, &mut self.v.wizard);
        let changing = w.changing;
        let host = Host::Setup {
            first: s.setup.holding,
        };
        let mut form = w.form.take().unwrap_or_else(|| {
            c.map_or_else(|| BridgeEdit::create(source), BridgeEdit::from_connection)
        });
        let refused = c.filter(|_| !changing || stand(c) == Stand::Refused);
        let why = form.problem().map(str::to_owned);
        let why = why.or_else(|| Some(s.notice.clone()).filter(|n| !n.is_empty()));
        let why = why.or_else(|| refused.map(|c| words(c).to_owned()));

        let p = ui.painter().clone();
        let width = FORM.min(r.width() - 80.);
        let why = why.map(|why| {
            let why = crate::event::line(&why, 400);
            paragraph(&p, &visible(&p, &why, false), width, 14., t.danger)
        });
        let above = why.as_ref().map_or(0., |why| why.size().y + 12.);
        let foot = FOOT + above + BTN_LG + FOOT;
        let area = Rect::from_min_max(
            r.min,
            pos2(r.right(), (r.bottom() - foot).max(r.top() + 1.)),
        );
        let (end, ()) = page(ui, t, area, FORM, |a| {
            let name = if changing {
                source.name().to_owned()
            } else {
                format!("Connect {}", source.name())
            };
            let width = measure(&p, &name, 23., "B");
            let left = a.x + (a.w - width - 40.) / 2.;
            a.y += 24.;
            let glyph = Icon::from_source(source);
            icon(a.ui.painter(), glyph, pos2(left + 14., a.y), 28., t.text);
            label(a.ui.painter(), left + 40., a.y, &name, 23., "B", t.text);
            a.y += 44.;
            form.fields(a, c, false, host);
        });
        let mut y = area.bottom();
        if end > y + 1. {
            t.rule(&p, r.left(), y, r.width());
        } else {
            y = end;
        }
        y += FOOT;
        let left = r.center().x - width / 2.;
        if let Some(why) = why {
            let height = why.size().y;
            p.galley(pos2(left, y), why, t.danger);
            y += height + 12.;
        }
        // Enter in a field that has one line sends the form, too.
        let open = Popup::is_any_open(ui.ctx());
        let left_field = !open && pressed(ui) && ui.memory(|m| m.focused().is_none());
        let a = Page {
            ui,
            t,
            x: left,
            y,
            w: width,
        };
        let (skip, name) = if changing {
            ("Cancel".to_owned(), "Save and continue")
        } else if refused.is_some() {
            (format!("Skip {}", source.name()), "Try again")
        } else {
            (format!("Skip {}", source.name()), "Connect and continue")
        };
        let size = a.action_width(name, None);
        let ready = form.is_complete(false);
        let button = rect(a.end() - size, y, size, BTN_LG);
        // The button comes before the way past it, for the keyboard.
        let send = t.button(a.ui, button, name, None, primary(ready));
        let skip = t.ghost_button(a.ui, a.x, y, BTN_LG, &skip, None);
        let command = (send || ready && (enter || left_field))
            .then(|| form.command(c, false, host))
            .flatten();
        self.v.wizard.form = Some(form);
        if let Some(command) = command {
            if !s.notice.is_empty() {
                (self.send)(Command::ClearNotice);
            }
            self.attempt(ui, c, vec![command]);
        } else if skip && changing {
            self.v.wizard.changing = false;
            self.v.wizard.form = None;
        } else if skip {
            self.move_to(ui, Move::Pass);
        }
        if send || skip {
            ui.ctx().request_repaint();
        }
    }

    /// Sends what is to connect a service. The page goes on once that has worked.
    fn attempt(&mut self, ui: &Ui, c: Option<&Connection>, commands: Vec<Command>) {
        self.v.wizard.tried = Some(Tried {
            revision: c.map(|c| c.revision),
            notice: self.s.notice.clone(),
            at: ui.input(|i| i.time),
            done: false,
        });
        for command in commands {
            (self.send)(command);
        }
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f64(ANSWER));
    }

    /// A service that has connected, for whoever comes back to it.
    fn connected(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        r: Rect,
        source: Source,
        c: &Connection,
        enter: bool,
    ) {
        let r = self.told(ui, t, r);
        let (status, color) = connection_status(c, t);
        let working = matches!(
            c.condition(domain::now()),
            Condition::Connected | Condition::Ready | Condition::Scanning | Condition::CatchingUp
        );
        let loaded = c.wire.as_ref();
        let loaded = loaded.is_some_and(|w| w.online && w.settings.is_some());
        page(ui, t, r, FORM, |a| {
            emblem(a, r, source);
            title(a, &format!("{} is connected", source.name()));
            words_below(a, &bridge_detail(c), t.muted);
            if !working {
                words_below(a, status, color);
            }
            if let Some(glance) = glance(c) {
                a.y += 6.;
                if let Some(share) = glance.share {
                    let bar = rect(a.x + a.w / 2. - 160., a.y + 4., 320., 4.);
                    a.ui.painter().rect_filled(bar, 2, t.hover);
                    let done = rect(bar.left(), bar.top(), (320. * share).max(4.), 4.);
                    a.ui.painter().rect_filled(done, 2, t.orange);
                    a.y += 18.;
                }
                words_below(a, &glance.text, t.muted);
                if glance.again && quiet(a, "Try again") {
                    (self.send)(Command::Import(c.id, Lookback::Now));
                }
            }
            a.y += 20.;
            if act(a, "Continue", ButtonStyle::Primary, enter) {
                self.move_to(a.ui, Move::Next);
            }
            if loaded && quiet(a, "Change settings") {
                self.v.wizard.changing = true;
                self.v.wizard.form = None;
            }
            a.y += 24.;
        });
    }

    /// A connection whose settings can't be changed now, and what helps.
    fn stuck(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        r: Rect,
        source: Source,
        c: &Connection,
        stand: Stand,
        enter: bool,
    ) {
        let r = self.told(ui, t, r);
        let name = source.name();
        let (heading, detail, action) = match stand {
            Stand::OtherAccount => (
                "This is another account".to_owned(),
                "Disconnect the first one to use this one. Past events stay.".into(),
                format!("Disconnect {name}"),
            ),
            Stand::Paused => (format!("{name} is paused"), String::new(), "Resume".into()),
            _ => (
                format!("{name} didn’t connect"),
                words(c).to_owned(),
                "Try again".into(),
            ),
        };
        page(ui, t, r, FORM, |a| {
            emblem(a, r, source);
            title(a, &heading);
            if !detail.is_empty() {
                words_below(a, &detail, t.muted);
            }
            a.y += 18.;
            // Nobody disconnects something by pressing Enter once too often.
            let enter = enter && stand != Stand::OtherAccount;
            if act(a, &action, ButtonStyle::Primary, enter) {
                match stand {
                    Stand::OtherAccount => (self.send)(Command::Disconnect(c.id)),
                    Stand::Paused => {
                        self.attempt(a.ui, Some(c), vec![Command::Enable(c.id, true)]);
                    }
                    // It starts anew at once instead of after a while.
                    _ => {
                        let again = [false, true].map(|on| Command::Enable(c.id, on));
                        self.attempt(a.ui, Some(c), again.into());
                    }
                }
            }
            // Its settings may be the reason, and there is nothing from it yet that could be lost.
            if stand == Stand::Away && c.account.is_empty() && quiet(a, "Start over") {
                (self.send)(Command::Disconnect(c.id));
            }
            if quiet(a, &format!("Skip {name}")) {
                self.move_to(a.ui, Move::Pass);
            }
            a.y += 24.;
        });
    }

    fn find_work(&mut self, ui: &mut Ui, t: &Theme, r: Rect, enter: bool) {
        let r = self.told(ui, t, r);
        let s = self.s;
        // One review at a time. Another search would take the drafts away without a word.
        if let Some(d) = self.open_work().and_then(|id| s.discovery(id)) {
            let own = s.setup.review == Some(d.id);
            let line = match summary(d) {
                line if line.is_empty() => "The Sorting Hat is still searching.".into(),
                line => line,
            };
            page(ui, t, r, FORM, |a| {
                hat(a, r);
                title(a, "You have a review open");
                words_below(a, &line, t.muted);
                a.y += 18.;
                if act(a, "Continue review", ButtonStyle::Primary, enter) {
                    if own {
                        self.move_to(a.ui, Move::To(Step::Review));
                    } else {
                        // That of the regular app has its place there.
                        self.v.go(Drafts(d.id));
                        self.move_to(a.ui, Move::Skip);
                    }
                }
                if own && quiet(a, "Discard and search again") {
                    self.v.left = Some(d.id);
                    (self.send)(Command::CloseReview(d.id));
                }
                if quiet(a, "I’ll do it later") {
                    self.move_to(a.ui, Move::Skip);
                }
            });
            return;
        }
        if s.connections.is_empty() {
            page(ui, t, r, FORM, |a| {
                hat(a, r);
                title(a, "Nothing is connected yet");
                words_below(a, "You can do that any time in Settings.", t.muted);
                a.y += 18.;
                if act(a, "Open Armageddon", ButtonStyle::Primary, enter) {
                    self.move_to(a.ui, Move::Skip);
                }
            });
            return;
        }
        let mut choices = std::mem::take(&mut self.v.wizard.choices);
        choices.enter = enter;
        let (_, (chosen, later)) = page(ui, t, r, FORM, |a| {
            // Where a tall window has room to spare.
            a.y += ((r.height() - 560.) * 0.35).max(0.);
            let chosen = self.choose_work(a, &mut choices);
            let later = quiet(a, "I’ll do it later");
            a.y += 16.;
            (chosen, later)
        });
        let back = choices.back.unwrap_or(s.setup.back);
        let now = (choices.without.iter().copied().collect::<Vec<_>>(), back);
        self.v.wizard.choices = choices;
        if self.v.wizard.noted != now {
            self.v.wizard.noted.clone_from(&now);
            let (without, back) = now;
            (self.send)(Command::Setup(Move::Options { without, back }));
        }
        match chosen {
            Some(Chosen::Find { sources, from }) => {
                (self.send)(Command::FindWork { sources, from });
            }
            Some(Chosen::Import(ids)) => {
                for id in ids {
                    (self.send)(Command::Import(id, back));
                }
            }
            Some(Chosen::Again(ids)) => {
                for id in ids {
                    (self.send)(Command::Import(id, Lookback::Now));
                }
            }
            None => {}
        }
        if later {
            self.move_to(ui, Move::Skip);
        }
    }

    /// The shared review.
    fn drafts_of_setup(&mut self, ui: &mut Ui, t: &Theme, r: Rect) {
        let r = self.told(ui, t, r);
        let Some(id) = self.s.setup.review else {
            return;
        };
        match self.shape(ui, t, r, id) {
            Some(Leave::Options) => (self.send)(Command::CloseReview(id)),
            Some(Leave::Finish) => self.move_to(ui, Move::Skip),
            None => {}
        }
    }

    fn finished(&mut self, ui: &mut Ui, t: &Theme, r: Rect, enter: bool) {
        let r = self.told(ui, t, r);
        let s = self.s;
        let done = s.setup.totals.unwrap_or_default();
        let bridges = s.connections.iter().filter(|c| c.enabled && confirmed(c));
        let imports = bridges.clone().map(|c| c.import_summary(domain::now()));
        let events = imports.map(|import| import.events).sum();
        let kinds = [
            (done.created, "workstream", "created"),
            (done.extended, "workstream", "extended"),
            (done.guidelines, "guideline", "saved"),
            (bridges.clone().count(), "bridge", "connected"),
            (events, "event", "imported"),
        ];
        let running = |c: &&Connection| {
            let import = c.import_summary(domain::now());
            matches!(import.state, Progress::Running(_) | Progress::Waiting)
        };
        let running: Vec<_> = bridges.filter(running).map(|c| c.name.clone()).collect();
        let (_, enter) = page(ui, t, r, FORM, |a| {
            hat(a, r);
            title(a, "You’re all set!");
            a.y += 6.;
            for (n, one, what) in kinds {
                if n > 0 {
                    let (at, middle) = (pos2(a.x + a.w / 2., a.y + 13.), Align2::CENTER_CENTER);
                    let line = format!("{} {what}", number(n, one));
                    a.ui.painter().text(at, middle, line, font(16., "R"), t.ink);
                    a.y += 28.;
                }
            }
            if !running.is_empty() {
                a.y += 10.;
                let verb = if running.len() == 1 { "is" } else { "are" };
                let line = format!("{} {verb} still importing.", listed(&running));
                words_below(a, &line, t.muted);
            }
            a.y += 24.;
            act(a, "Open Armageddon", ButtonStyle::Primary, enter)
        });
        if enter {
            self.move_to(ui, Move::Enter);
        }
    }
}

/// Whether Enter has just gone down. One that is held doesn't rush through the pages.
fn pressed(ui: &Ui) -> bool {
    let enter = |e: &Event| {
        matches!(
            e,
            Event::Key {
                key: Key::Enter,
                pressed: true,
                repeat: false,
                ..
            }
        )
    };
    ui.input(|i| i.events.iter().any(enter))
}

fn hat(a: &mut Page, r: Rect) {
    a.y += (r.height() * 0.2).max(40.);
    let at = pos2(a.x + a.w / 2., a.y);
    sorting_hat(a.ui.painter(), at, 4.7, a.t.dark);
    a.y += 66.;
}

fn emblem(a: &mut Page, r: Rect, source: Source) {
    a.y += (r.height() * 0.2).max(40.);
    let at = pos2(a.x + a.w / 2., a.y);
    icon(a.ui.painter(), Icon::from_source(source), at, 52., a.t.text);
    a.y += 62.;
}

/// A service with its checkbox, or as connected without one.
fn tile(a: &Page, r: Rect, source: Source, on: Option<bool>) -> bool {
    let (t, p) = (a.t, a.ui.painter());
    p.rect(r, RADIUS_LG, t.pop, (1., t.line), StrokeKind::Inside);
    let hit = on.is_some() && t.hit(a.ui, r.shrink(3.), source.name());
    let cy = r.center().y;
    let glyph = Icon::from_source(source);
    icon(p, glyph, pos2(r.left() + 32., cy), 26., t.text);
    label(p, r.left() + 58., cy, source.name(), 16., "M", t.text);
    match on {
        Some(on) => t.tick(p, pos2(r.right() - 27., cy), Some(on), false),
        None => right(p, r.right() - 18., cy, "Connected", 14., t.green),
    }
    hit
}
