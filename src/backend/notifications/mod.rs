//! System notifications about what needs the person while they work in another window. Best
//! effort and without actions. They say in the app's own words that something waits and never
//! what: no text of an agent or a provider leaves the app this way.
use super::*;
use crossbeam_channel::RecvTimeoutError;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", test))]
mod permission;
#[cfg(test)]
mod tests;
#[cfg(target_os = "linux")]
pub(super) use linux::desktop;
#[cfg(target_os = "macos")]
pub(super) use macos::desktop;

/// The window has this long to show something by itself, and more can join it.
const WAIT: Duration = Duration::from_secs(1);
/// How long the system may take to show one.
const LIFETIME: Duration = Duration::from_secs(2);

/// Why something waits for the person, the most urgent first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Need {
    Permission,
    Question,
    Countdown,
    Unconfirmed,
    Failed,
    Review,
}

/// What waits for the person. An action that waits for something else than before is new again.
fn waiting(s: &State) -> BTreeSet<(Id, Need)> {
    let need = |item| match item {
        Waiting::Question(m) => Some((m.id, Need::Question)),
        Waiting::Subagent(t) => Some((t.id, Need::Question)),
        // It has waited since v0.3.0.
        Waiting::Decision(p) if p.imported() => None,
        Waiting::Decision(p) => {
            let need = match (&p.status, &p.change) {
                (Status::Pending, Change::Permission(_)) => Need::Permission,
                (Status::Countdown(_), _) => Need::Countdown,
                (Status::Unknown, _) => Need::Unconfirmed,
                (Status::Failed, _) => Need::Failed,
                _ => Need::Review,
            };
            Some((p.id, need))
        }
    };
    s.waiting().into_iter().filter_map(need).collect()
}

impl Need {
    /// How long it can wait after another notification, unless the person looks at the window.
    /// Agents can't ring all the time, but a timer doesn't wait.
    fn pause(self) -> Duration {
        Duration::from_secs(match self {
            Self::Countdown => 0,
            Self::Permission | Self::Question => 10,
            Self::Unconfirmed | Self::Failed | Self::Review => 30,
        })
    }
    fn has_sound(self) -> bool {
        matches!(self, Self::Permission | Self::Question)
    }
    /// The title, the text below it, and what it's called after "Also".
    fn words(self, n: usize) -> [String; 3] {
        let words = match (self, n) {
            (Self::Permission, 1) => [
                "Permission needed",
                "An agent is paused until you answer",
                "a permission request",
            ],
            (Self::Permission, _) => [
                "{n} permissions needed",
                "Agents are paused until you answer",
                "{n} permission requests",
            ],
            (Self::Question, 1) => [
                "An agent has a question",
                "Open Armageddon to answer",
                "a question",
            ],
            (Self::Question, _) => [
                "{n} questions from agents",
                "Open Armageddon to answer",
                "{n} questions",
            ],
            (Self::Countdown, 1) => [
                "Countdown started",
                "Review it in Proposals before it sends",
                "a countdown",
            ],
            (Self::Countdown, _) => [
                "{n} countdowns started",
                "Review them in Proposals before they send",
                "{n} countdowns",
            ],
            (Self::Unconfirmed, 1) => [
                "Action unconfirmed",
                "Check the outcome in Proposals",
                "an unconfirmed action",
            ],
            (Self::Unconfirmed, _) => [
                "{n} actions unconfirmed",
                "Check the outcomes in Proposals",
                "{n} unconfirmed actions",
            ],
            (Self::Failed, 1) => [
                "Action didn’t go through",
                "Review it in Proposals",
                "a failed action",
            ],
            (Self::Failed, _) => [
                "{n} actions didn’t go through",
                "Review them in Proposals",
                "{n} failed actions",
            ],
            (Self::Review, 1) => ["New proposal", "Review it in Proposals", "a new proposal"],
            (Self::Review, _) => [
                "{n} new proposals",
                "Review them in Proposals",
                "{n} new proposals",
            ],
        };
        words.map(|s| s.replace("{n}", &n.to_string()))
    }
}

pub(super) struct Banner {
    pub(super) title: String,
    pub(super) body: String,
    pub(super) sound: bool,
    deadline: Instant,
}

impl Banner {
    fn current(&self, closed: &AtomicBool) -> bool {
        !closed.load(Ordering::Acquire) && Instant::now() < self.deadline
    }
}

/// Shows a notification, and returns whether to look again because the person has only now
/// allowed them.
pub(super) type Show = Box<dyn FnMut(&Banner, &AtomicBool) -> bool + Send>;

/// What waits, and what of it the person may not know yet.
struct Watch {
    known: BTreeSet<(Id, Need)>,
    news: Vec<((Id, Need), Instant)>,
    shown: Option<Instant>,
}

impl Watch {
    /// What waits already is no news.
    fn new(s: &State) -> Self {
        Self {
            known: waiting(s),
            news: vec![],
            shown: None,
        }
    }

    fn update(&mut self, s: &State, at: Instant) {
        let waiting = waiting(s);
        self.news.retain(|(item, _)| waiting.contains(item));
        let new = waiting.difference(&self.known).map(|item| (*item, at));
        self.news.extend(new);
        self.known = waiting;
    }

    /// When to look at the news again.
    fn due(&self) -> Option<Instant> {
        let due = self.news.iter().map(|((_, need), at)| {
            let soon = *at + WAIT;
            let paused = |shown: Instant| soon.max(shown + need.pause());
            self.shown.map_or(soon, paused)
        });
        due.min()
    }

    /// One notification for all news, once it's time. `seen` is when the window was last drawn
    /// with the keyboard focus.
    fn banner(&mut self, now: Instant, seen: Option<Instant>) -> Option<Banner> {
        if let Some(seen) = seen {
            self.news.retain(|(_, at)| *at > seen);
            self.shown = self.shown.filter(|at| *at > seen);
        }
        if self.due()? > now {
            return None;
        }
        let mut counts = BTreeMap::new();
        for ((_, need), _) in &self.news {
            *counts.entry(*need).or_insert(0) += 1;
        }
        let sound = counts.keys().any(|need| need.has_sound());
        let mut words = counts.into_iter().map(|(need, n)| need.words(n));
        let [title, body, _] = words.next()?;
        let others: Vec<_> = words.map(|[_, _, name]| name).collect();
        let body = match others.split_last() {
            None => body,
            Some((last, [])) => format!("Also {last}"),
            Some((last, others)) => format!("Also {} and {last}", others.join(", ")),
        };
        Some(Banner {
            title,
            body,
            sound,
            deadline: now + LIFETIME,
        })
    }

    fn shown(&mut self, at: Instant) {
        self.news.clear();
        self.shown = Some(at);
    }
}

#[derive(Default)]
struct Slot {
    /// The latest state and when the window got it.
    state: Option<(Arc<State>, Instant)>,
    seen: Option<Instant>,
}

/// The coordinator and the window only leave a note here. A thread of its own does the rest.
pub(super) struct Notifier {
    ctx: Context,
    slot: Arc<Mutex<Slot>>,
    changed: Sender<()>,
}

impl Notifier {
    pub(super) fn start(
        ctx: Context,
        s: &State,
        closing: Arc<AtomicBool>,
        mut show: Show,
    ) -> Option<Self> {
        let (changed, changes) = bounded(1);
        let slot = Arc::<Mutex<Slot>>::default();
        let latest = slot.clone();
        let mut watch = Watch::new(s);
        let run = move || {
            let mut again = false;
            loop {
                let woken = match watch.due() {
                    Some(at) => changes.recv_deadline(at),
                    None => changes.recv().map_err(RecvTimeoutError::from),
                };
                if woken == Err(RecvTimeoutError::Disconnected) || closing.load(Ordering::Acquire) {
                    return;
                }
                let (state, seen) = {
                    let mut slot = lock(&latest);
                    (slot.state.take(), slot.seen)
                };
                if let Some((s, at)) = state {
                    watch.update(&s, at);
                }
                let now = Instant::now();
                if let Some(banner) = watch.banner(now, seen) {
                    again = show(&banner, &closing) && !again;
                    if !again {
                        watch.shown(now);
                    }
                }
            }
        };
        thread::Builder::new()
            .name("notifications".into())
            .spawn(run)
            .ok()?;
        Some(Self { ctx, slot, changed })
    }

    /// Before the window is asked to draw this state.
    pub(super) fn update(&self, s: &Arc<State>) {
        lock(&self.slot).state = Some((s.clone(), Instant::now()));
        let _ = self.changed.try_send(());
    }

    /// For each frame that is drawn. A hidden window draws none, but may still believe that it
    /// has the focus.
    pub(super) fn drawn(&self) {
        if self.ctx.input(|i| i.focused) {
            lock(&self.slot).seen = Some(Instant::now());
        }
    }
}

fn lock(slot: &Mutex<Slot>) -> std::sync::MutexGuard<'_, Slot> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
