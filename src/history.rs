//! What a bridge brings from before it was connected: how far back the person asked for, and
//! what of that is here, for each watched place. Live scans keep their own record in `scans`,
//! and neither moves the other.
//!
//! The coordinator asks a bridge for one window of one place at a time, the newest first. All
//! that it needs for the next one is stored, so an import goes on where it was after a restart.
use crate::{
    domain::{Connection, Time},
    scans::{Watch, Window, cover},
};
use armageddon_proto::{BridgeState, ErrorCode, Hello, RequestId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const DAY: Time = 86_400;
const HOUR: Time = 3600;
/// How long a bridge may work on one window. Longer than the ten minutes after which its own SDK
/// ends a scan, so that the bridge can still say what became of it.
pub const PATIENCE: Time = 690;
/// How much later its answer may arrive.
pub const GRACE: Time = 60;
/// How many windows of one place an import asks for before the person has to ask again.
const MOST_REQUESTS: u32 = 2000;
/// How often in a row a place may fail before an import leaves out the window. If the next one
/// fails as well, it leaves out the rest of the place.
const MOST_FAILURES: u8 = 6;
/// The wait after the first failure. Each further one doubles it.
const PAUSE: Time = 30;
/// After so many short windows in a row that weren't complete either, length isn't the reason.
const STUCK: u8 = 3;
/// How many complete windows in a row make the next one longer.
const GROW_AFTER: u8 = 4;
/// Why something is missing after a cancel.
pub const NOT_YET: &str = "Not imported yet.";
/// What a service no longer has isn't worth telling below this part of the period, one in so many.
const SLIVER: Time = 50;
/// How many earlier requests are remembered. A bridge can still answer them.
const KEPT: usize = 16;

/// How far back to import when a bridge is connected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lookback {
    /// Nothing from before.
    #[default]
    Now,
    Days(u16),
    /// Since a date that the person chose.
    Since(Time),
}

impl Lookback {
    /// What the dropdown offers beside a date of one's own.
    pub const CHOICES: [Self; 5] = [
        Self::Now,
        Self::Days(1),
        Self::Days(7),
        Self::Days(30),
        Self::Days(90),
    ];

    /// The first moment to import for a bridge that connects at `at`. None for nothing.
    pub fn from(self, at: Time) -> Option<Time> {
        let from = match self {
            Self::Now => return None,
            Self::Days(days) => at - Time::from(days) * DAY,
            Self::Since(from) => from,
        };
        Some(from.max(0)).filter(|from| *from < at)
    }
}

/// The past of one connection. The two dates never move each other: `from` can go further back
/// later, and `sort_from` stays where it was when the bridge connected.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    /// What was chosen before the bridge could sign in. It is resolved once, when it does.
    pub wanted: Lookback,
    /// The earliest time asked for (`import_from`).
    pub from: Option<Time>,
    /// The earliest time that is sorted by itself (`auto_sort_from`): when the bridge connected.
    pub sort_from: Option<Time>,
    /// The person has asked for what is missing and hasn't cancelled that. It stays on when
    /// everything is here, so that a place added later gets its past as well.
    pub running: bool,
    /// The window that the bridge is at work on.
    pub asked: Option<Asked>,
    /// The last requests that nobody waits for any more. Their answers are still good.
    pub late: Vec<Asked>,
    /// By watched place. One that is no longer watched keeps what it has.
    pub scopes: BTreeMap<String, Past>,
}

/// What of the past of one watched place is here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Past {
    /// Complete windows, sorted and apart from each other.
    pub covered: Vec<Window>,
    /// What this import has given up on, sorted. A late answer or a scan can still have covered
    /// some of it.
    pub gaps: Vec<Gap>,
    /// How many events the import has brought.
    pub events: usize,
    /// How long the next window is, in seconds. Shorter after one that had too much in it. 0 for
    /// as long as the bridge allows.
    pub step: Time,
    pub streak: u8,
    pub failures: u8,
    /// How many of the shortest windows in a row were incomplete.
    pub stuck: u8,
    /// How many windows were asked for since the person last asked.
    pub requests: u32,
    /// Not before this, after a failure.
    pub due: Time,
    /// Since when it reads what it does now, if its settings have changed that. Nothing that was
    /// read before counts, so an import has to bring everything up to then.
    pub anew: Time,
}

/// A window that could not be read, and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gap {
    pub window: Window,
    pub why: String,
    /// The service has nothing that old any more, so asking again is no use.
    pub lost: bool,
}

/// A window that a bridge was asked for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Asked {
    pub request: RequestId,
    pub scope: String,
    pub window: Window,
    /// Without an answer by then, it is asked for again.
    pub until: Time,
    /// The bridge has said what it could read. Only the end of the request is still to come.
    #[serde(default)]
    pub answered: bool,
}

/// What a bridge says about a window that it was asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// Everything since `from` is here. The service has nothing older, and maybe says why.
    Complete {
        from: Time,
        note: String,
    },
    /// Some of it is here, but anything could be missing.
    Partial(Trouble),
    Failed(Trouble),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Trouble {
    pub code: ErrorCode,
    /// For the person.
    pub why: String,
    /// The bridge says that trying again is no use.
    pub hopeless: bool,
}

impl Trouble {
    /// It is about the service or the account. All places wait, and a shorter window is no help.
    fn waits(&self) -> bool {
        matches!(
            self.code,
            ErrorCode::RateLimited | ErrorCode::Unavailable | ErrorCode::Unauthorized
        )
    }
}

/// The parts of a window that none of the others has, in order.
fn without(whole: Window, taken: impl IntoIterator<Item = Window>) -> Vec<Window> {
    let mut taken: Vec<_> = taken.into_iter().collect();
    taken.sort_unstable_by_key(|w| w.from);
    let (mut left, mut from) = (vec![], whole.from);
    for w in taken {
        let to = w.from.min(whole.to);
        if from < to {
            left.push(Window { from, to });
        }
        from = from.max(w.to);
    }
    if from < whole.to {
        left.push(Window { from, to: whole.to });
    }
    left
}

fn length(windows: &[Window]) -> Time {
    windows.iter().map(|w| w.to - w.from).sum()
}

impl Past {
    pub fn cover(&mut self, w: Window) {
        cover(&mut self.covered, w);
    }

    /// What a scan of its own has read, if that still counts.
    fn counts(&self, w: Window) -> Option<Window> {
        let from = w.from.max(self.anew);
        (from < w.to).then_some(Window { from, to: w.to })
    }

    /// Keeps what the scans of a place have read that is no longer watched.
    pub fn keep(&mut self, live: &[Window]) {
        for w in live {
            self.counts(*w).into_iter().for_each(|w| self.cover(w));
        }
    }

    /// Takes these windows out of the gaps.
    fn clear(&mut self, windows: &[Window]) {
        for gap in std::mem::take(&mut self.gaps) {
            let rest = without(gap.window, windows.iter().copied()).into_iter();
            self.gaps.extend(rest.map(|window| Gap {
                window,
                ..gap.clone()
            }));
        }
    }

    fn miss(&mut self, windows: Vec<Window>, why: &str, lost: bool) {
        self.clear(&windows);
        self.gaps.extend(windows.into_iter().map(|window| Gap {
            window,
            why: why.into(),
            lost,
        }));
        self.gaps.sort_by_key(|gap| gap.window.from);
        self.gaps.dedup_by(|next, gap| {
            let same =
                (&next.why, next.lost, next.window.from) == (&gap.why, gap.lost, gap.window.to);
            if same {
                gap.window.to = next.window.to;
            }
            same
        });
    }

    fn narrow(&mut self, window: Window, floor: Time) {
        self.step = ((window.to - window.from) / 2).max(floor);
    }
}

impl History {
    /// The request that this is, if the bridge can still answer it.
    pub fn request(&self, id: &RequestId) -> Option<&Asked> {
        let mut known = self.asked.iter().chain(&self.late);
        known.find(|asked| asked.request == *id)
    }

    /// Stops waiting for an answer, and names the request if the bridge can still be at work on
    /// it. If the answer comes after all, it is as good as any.
    pub fn put_aside(&mut self) -> Option<RequestId> {
        let asked = self.asked.take()?;
        let open = (!asked.answered).then(|| asked.request.clone());
        self.late.push(asked);
        let excess = self.late.len().saturating_sub(KEPT);
        self.late.drain(..excess);
        open
    }

    /// Ends the import, and names the request that the bridge can stop working on. Everything
    /// that is here stays.
    pub fn cancel(&mut self) -> Option<RequestId> {
        self.running = false;
        self.wanted = Lookback::Now;
        self.put_aside()
    }
}

impl Connection {
    fn hello(&self) -> Option<&Hello> {
        self.wire.as_ref()?.hello.as_ref()
    }

    /// Whether the bridge can read its past, once it has said what it can do. It can't know that
    /// before it has signed in: it has no places then.
    pub fn has_history(&self) -> Option<bool> {
        let hello = self.hello().filter(|_| self.history.sort_from.is_some())?;
        let mut kinds = hello.request_kinds.iter();
        Some(kinds.any(|d| d.kind.as_str() == "history"))
    }

    /// Whether the bridge can be asked for a window now.
    pub fn can_import(&self) -> bool {
        if self.wire.is_none() {
            // Only the demo runs such a connection, and only pretends to import.
            return self.enabled;
        }
        // With other settings than it has said hello with, it could still read the old place.
        let online = self.wire.as_ref().is_some_and(|w| w.online && !w.edited);
        let signed_in = self.hello().is_some_and(|hello| {
            let account = hello.account.as_ref().map(|a| a.id.as_str());
            matches!(hello.state, BridgeState::Ok | BridgeState::Degraded)
                && account == Some(self.account.as_str())
        });
        self.enabled && online && signed_in && self.has_history() == Some(true)
    }

    /// The longest window that the bridge takes.
    pub fn longest(&self) -> Time {
        let limits = self.hello().and_then(|hello| hello.limits.as_ref());
        let seconds = limits.and_then(|limits| limits.history_seconds);
        seconds.map_or(DAY, |seconds| Time::from(seconds).max(1))
    }

    /// The bridge has signed in. Sets both dates the first time, and never again.
    pub fn signed_in(&mut self, at: Time) {
        if self.history.sort_from.is_some() {
            return;
        }
        // The places know since when, also those from before there were imports.
        let since = self.watches.values().map(Watch::watched_since).min();
        let since = since.unwrap_or(at);
        let from = self.history.wanted.from(since);
        self.history.sort_from = Some(since);
        self.history.from = Some(from.unwrap_or(since));
        self.history.running = from.is_some();
    }

    /// Import what is missing since then. `Now` keeps the date that there is, and tries again
    /// what the last import has given up on. Only if nothing else is missing, that includes what
    /// the service no longer had.
    pub fn import(&mut self, back: Lookback, at: Time) -> Result<(), String> {
        if matches!(back, Lookback::Since(from) if from >= at) {
            return Err("Choose a date in the past.".into());
        }
        if self.has_history() == Some(false) {
            return Err(format!("{} can't import older events.", self.name));
        }
        let h = &mut self.history;
        let Some(sort_from) = h.sort_from else {
            if back != Lookback::Now {
                h.wanted = back;
            }
            return Ok(());
        };
        let start = h.from.unwrap_or(sort_from);
        h.from = Some(back.from(at).map_or(start, |from| from.min(start)));
        h.running = true;
        for past in h.scopes.values_mut() {
            past.gaps.retain(|gap| gap.lost);
            (past.failures, past.stuck) = (0, 0);
            (past.requests, past.due) = (0, 0);
        }
        if back == Lookback::Now && self.watches.keys().all(|s| self.missing(s).is_empty()) {
            let pasts = self.history.scopes.values_mut();
            pasts.for_each(|past| past.gaps.clear());
        }
        Ok(())
    }

    /// These places read something else from now on, such as another server or an edited search.
    /// What was read before says nothing about that. Names the request that the bridge can stop
    /// working on.
    pub fn forget(&mut self, places: &BTreeSet<String>, at: Time) -> Option<RequestId> {
        let h = &mut self.history;
        for place in places {
            let past = h.scopes.entry(place.clone()).or_default();
            *past = Past {
                events: past.events,
                anew: at,
                ..Default::default()
            };
        }
        h.late.retain(|asked| !places.contains(&asked.scope));
        let asked = h.asked.take_if(|asked| places.contains(&asked.scope))?;
        (!asked.answered).then_some(asked.request)
    }

    /// Until when only an import can bring what a place has: until its own scans began, or until
    /// they began to read what they do now. This is not where sorting starts.
    pub fn past_until(&self, scope: &str) -> Option<Time> {
        let since = self.watches.get(scope)?.watched_since();
        let past = self.history.scopes.get(scope);
        Some(past.map_or(since, |past| past.anew.max(since)))
    }

    /// What was asked for of a place.
    fn wanted(&self, scope: &str) -> Option<Window> {
        let (from, to) = (self.history.from?, self.past_until(scope)?);
        (from < to).then_some(Window { from, to })
    }

    /// What is here of a place, from imports and from its scans.
    fn here(&self, scope: &str) -> impl Iterator<Item = Window> {
        let past = self.history.scopes.get(scope);
        let live = self.watches.get(scope).map(|watch| &watch.covered);
        let live = live.into_iter().flatten();
        let live = live.filter_map(move |w| past.map_or(Some(*w), |past| past.counts(*w)));
        let imported = past.into_iter().flat_map(|past| &past.covered);
        imported.copied().chain(live)
    }

    fn gaps(&self, scope: &str) -> &[Gap] {
        let past = self.history.scopes.get(scope);
        past.map_or(&[], |past| past.gaps.as_slice())
    }

    /// What an import still has to ask for.
    fn missing(&self, scope: &str) -> Vec<Window> {
        let gaps = self.gaps(scope).iter().map(|gap| gap.window);
        self.wanted(scope).map_or_else(Vec::new, |wanted| {
            without(wanted, self.here(scope).chain(gaps))
        })
    }

    /// The next window to ask the bridge for: the newest one of all places.
    pub fn next_import(&self, at: Time) -> Option<(String, Window)> {
        if !self.history.running || self.history.asked.is_some() {
            return None;
        }
        let longest = self.longest();
        let windows = self.watches.keys().filter_map(|scope| {
            let past = self.history.scopes.get(scope);
            if past.is_some_and(|past| past.due > at) {
                return None;
            }
            let Window { from, to } = self.missing(scope).pop()?;
            let step = past.map(|past| past.step).filter(|step| *step > 0);
            let step = step.map_or(longest, |step| step.min(longest));
            let from = from.max(to - step);
            Some((scope, Window { from, to }))
        });
        let (scope, window) = windows.min_by_key(|(_, w)| std::cmp::Reverse(w.to))?;
        Some((scope.clone(), window))
    }

    pub fn import_asked(&mut self, asked: Asked) {
        let past = self.history.scopes.entry(asked.scope.clone()).or_default();
        past.requests = past.requests.saturating_add(1);
        self.history.asked = Some(asked);
    }

    /// Notes what a bridge says about a window. Of an answer that nobody waits for any more only
    /// what it has brought counts.
    pub fn import_answered(&mut self, request: &RequestId, answer: Answer, at: Time) {
        let longest = self.longest();
        let floor = HOUR.min(longest);
        let mut asked = self.history.asked.as_mut();
        let mut asked = asked.as_mut().filter(|asked| asked.request == *request);
        if let Some(asked) = &mut asked {
            if asked.answered {
                return;
            }
            asked.answered = true;
            asked.until = asked.until.min(at + GRACE);
        }
        let current = asked.is_some();
        let Some(Asked { scope, window, .. }) = self.history.request(request).cloned() else {
            return;
        };
        let older = |from| {
            self.history.from.map(|start| Window {
                from: start,
                to: from,
            })
        };
        let lost = match &answer {
            Answer::Complete { from, .. } if *from > window.from => {
                let all = older((*from).min(window.to));
                all.map_or_else(Vec::new, |all| without(all, self.here(&scope)))
            }
            _ => vec![],
        };
        let past = self.history.scopes.entry(scope.clone()).or_default();
        match answer {
            Answer::Complete { from, note } => {
                let from = from.clamp(window.from, window.to);
                let to = window.to;
                past.cover(Window { from, to });
                let nothing = "The service has nothing older.";
                let why = if note.is_empty() { nothing } else { &note };
                past.miss(lost, why, true);
                if current {
                    past.streak += 1;
                    if past.streak >= GROW_AFTER {
                        past.step = past.step.saturating_mul(2).min(longest);
                        past.streak = 0;
                    }
                    (past.failures, past.stuck, past.due) = (0, 0, 0);
                }
            }
            _ if !current => return,
            Answer::Partial(t) => {
                past.streak = 0;
                if window.to - window.from > floor && past.stuck < STUCK {
                    past.narrow(window, floor);
                } else if !t.waits() {
                    past.miss(vec![window], &t.why, false);
                    past.stuck = past.stuck.saturating_add(1);
                    if past.stuck >= STUCK {
                        past.step = longest;
                    }
                }
                if t.waits() {
                    self.wait(&scope, window, &t, at);
                } else {
                    (past.failures, past.due) = (0, 0);
                }
            }
            Answer::Failed(t) if t.hopeless => self.give_up(&scope, &t.why),
            Answer::Failed(t) => {
                past.streak = 0;
                if !t.waits() {
                    past.narrow(window, floor);
                }
                self.wait(&scope, window, &t, at);
            }
        }
        let past = self.history.scopes.get(&scope);
        if past.is_some_and(|past| past.requests >= MOST_REQUESTS) {
            self.give_up(
                &scope,
                "This takes very long. Try again to go on from here.",
            );
        }
    }

    fn wait(&mut self, scope: &str, window: Window, t: &Trouble, at: Time) {
        let past = self.history.scopes.entry(scope.into()).or_default();
        past.failures = past.failures.saturating_add(1);
        if past.failures >= MOST_FAILURES {
            // It can be about this window alone. So the next one is tried as well, but only once.
            let first = past.failures == MOST_FAILURES;
            past.miss(vec![window], &t.why, false);
            past.due = 0;
            if first && !self.missing(scope).is_empty() {
                return;
            }
            return self.give_up(scope, &t.why);
        }
        let due = at + (PAUSE << (past.failures - 1));
        past.due = due;
        if t.waits() {
            for scope in self.watches.keys() {
                let past = self.history.scopes.entry(scope.clone()).or_default();
                past.due = past.due.max(due);
            }
        }
    }

    /// Leaves out what is still missing of a place, until the person asks again.
    fn give_up(&mut self, scope: &str, why: &str) {
        let missing = self.missing(scope);
        let past = self.history.scopes.entry(scope.into()).or_default();
        past.miss(missing, why, false);
        (past.failures, past.due) = (0, 0);
    }

    /// Whether to stop waiting for the bridge's answer: it is late, or the place is gone.
    pub fn import_overdue(&self, at: Time) -> bool {
        let asked = self.history.asked.as_ref();
        asked.is_some_and(|asked| asked.until <= at || !self.watches.contains_key(&asked.scope))
    }

    /// Stops waiting, so that the window is asked for again. Names the request if the bridge can
    /// still be at work on it.
    pub fn drop_import(&mut self, at: Time) -> Option<RequestId> {
        let asked = self.history.asked.as_ref()?;
        // A bridge that was away, or an app that was closed, says nothing about the window.
        let late = at - asked.until;
        if !asked.answered && (0..GRACE).contains(&late) && self.can_import() {
            let trouble = Trouble {
                code: ErrorCode::Expired,
                why: "The bridge didn't answer in time.".into(),
                hopeless: false,
            };
            let request = asked.request.clone();
            self.import_answered(&request, Answer::Failed(trouble), at);
            self.history.asked.as_mut()?.answered = false;
        }
        self.history.put_aside()
    }

    /// How an import stands, for the person. This is all that a page about it needs. It changes
    /// with the connection, and with `at` only in what waits.
    pub fn import_summary(&self, at: Time) -> Summary {
        let h = &self.history;
        let labels = self.hello().map(|hello| &hello.scopes);
        let label = |scope: &str| {
            let decl = labels?.iter().find(|d| d.id.as_str() == scope)?;
            Some(decl.label.clone()).filter(|label| !label.trim().is_empty())
        };
        let (mut all, mut left) = (0, 0);
        let places = self.watches.iter().map(|(scope, watch)| {
            let past = h.scopes.get(scope);
            let cutoff = watch.watched_since();
            let until = self.past_until(scope).unwrap_or(cutoff);
            let missing = self.missing(scope);
            let wanted = self.wanted(scope);
            let absent = wanted.map_or_else(Vec::new, |w| without(w, self.here(scope)));
            let length_of = |w: Window| w.to - w.from;
            let whole = wanted.map_or(0, length_of);
            all += whole;
            left += length(&missing);
            // Some of it can be here by now. A date that moved leaves gaps outside.
            let mut gaps = vec![];
            for gap in self.gaps(scope) {
                let window = Window {
                    from: gap.window.from.max(wanted.map_or(until, |w| w.from)),
                    to: gap.window.to.min(until),
                };
                let rest = without(window, self.here(scope)).into_iter();
                gaps.extend(rest.map(|window| Gap {
                    window,
                    ..gap.clone()
                }));
            }
            // A service that keeps 90 days has a little less by the time the last of them is
            // read. `since` says so, and nobody can do anything about it.
            gaps.retain(|gap| !gap.lost || length_of(gap.window).saturating_mul(SLIVER) > whole);
            if !h.running {
                gaps.extend(missing.iter().map(|window| Gap {
                    window: *window,
                    why: NOT_YET.into(),
                    lost: false,
                }));
                gaps.sort_by_key(|gap| gap.window.from);
            }
            Place {
                id: scope.clone(),
                label: label(scope).unwrap_or_else(|| scope.clone()),
                since: absent
                    .last()
                    .map_or(wanted.map_or(until, |w| w.from), |w| w.to),
                reached: missing
                    .last()
                    .map_or(wanted.map_or(until, |w| w.from), |w| w.to),
                sort_from: cutoff,
                fraction: share(whole - length(&absent), whole),
                events: past.map_or(0, |past| past.events),
                gaps,
                waits_until: past
                    .map(|past| past.due)
                    .filter(|due| h.running && *due > at && !missing.is_empty()),
            }
        });
        let places: Vec<_> = places.collect();
        let asked = match (h.from, h.sort_from) {
            (Some(from), Some(sort_from)) => h.running || from < sort_from,
            _ => h.wanted != Lookback::Now,
        };
        let state = if !asked {
            Progress::NotAsked
        } else if self.has_history() == Some(false) {
            Progress::Unsupported
        } else if h.sort_from.is_none() || places.is_empty() {
            Progress::Waiting
        } else if left == 0 {
            if places.iter().all(|place| place.gaps.is_empty()) {
                Progress::Complete
            } else {
                Progress::Partial
            }
        } else if !h.running {
            Progress::Cancelled
        } else if self.can_import() {
            Progress::Running(share(all - left, all))
        } else {
            Progress::Waiting
        };
        Summary {
            from: h.from,
            sort_from: h.sort_from,
            since: places.iter().map(|place| place.since).max(),
            state,
            events: h.scopes.values().map(|past| past.events).sum(),
            places,
        }
    }
}

fn share(part: Time, whole: Time) -> f32 {
    if whole <= 0 {
        return 1.;
    }
    (part as f64 / whole as f64) as f32
}

/// How the import of a connection stands.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    /// The date asked for, the same as `sort_from` for nothing. None until the bridge has signed
    /// in for the first time. `Connection::history.wanted` has the choice until then.
    pub from: Option<Time>,
    /// Automatic sorting starts here. An event exactly then is sorted.
    pub sort_from: Option<Time>,
    /// Every place has everything from here on. None without places.
    pub since: Option<Time>,
    pub state: Progress,
    /// How many events imports have brought, also from places that are no longer watched. Events
    /// that a scan had found before don't count.
    pub events: usize,
    /// The places that are watched now, by ID.
    pub places: Vec<Place>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Progress {
    /// "From now on", and nothing older was asked for since.
    NotAsked,
    /// The bridge has no way to read its past.
    Unsupported,
    /// Something is missing, and the bridge is paused, offline or not signed in. It goes on by
    /// itself.
    Waiting,
    /// How much of the period is dealt with, from 0 to 1. That includes gaps.
    Running(f32),
    Complete,
    /// Nothing more comes by itself, and there are gaps.
    Partial,
    /// The person has cancelled it before it was complete.
    Cancelled,
}

/// One watched place in an import.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub id: String,
    pub label: String,
    /// It has everything from here on. The same as `sort_from` until something is imported.
    pub since: Time,
    /// An import has dealt with everything from here on. What it couldn't get is in `gaps`.
    pub reached: Time,
    /// When its own scans began. Later than that of the connection for a place added later.
    pub sort_from: Time,
    /// How much of the period is here, from 0 to 1. Gaps aren't.
    pub fraction: f32,
    pub events: usize,
    /// What isn't here and isn't coming by itself, oldest first. After a cancel, that is also
    /// everything that was still to come.
    pub gaps: Vec<Gap>,
    /// It has failed and is tried again then.
    pub waits_until: Option<Time>,
}

impl Summary {
    /// Whether `Command::Import(id, Lookback::Now)` can bring more. The service no longer has
    /// what is lost.
    pub fn can_retry(&self) -> bool {
        let mut gaps = self.places.iter().flat_map(|place| &place.gaps);
        !matches!(self.state, Progress::NotAsked | Progress::Unsupported)
            && gaps.any(|gap| !gap.lost)
    }
}

#[cfg(test)]
mod tests;
