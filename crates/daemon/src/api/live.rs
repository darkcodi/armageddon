//! The `inbox`, `workstreams`, `notifications` and `activity` topics (plan §3.3): what the
//! topics task holds of them, how it reads the store, and what it pushes.
//!
//! - **One read.** A proposal mark, a coverage change or an Attention deadline leads to
//!   one store job. It reads the Inbox (core's, fitted), the
//!   brief of each row that left it, and the notices the carry queued, together, so the queued
//!   notices are exactly those of the state read. The same job takes the final rows of asks
//!   that ended, even during a short wait between reads. A new ask still waiting gets one
//!   `asked` notice when allowed. A workstream mark refreshes its title on asks and in the list.
//! - **The diff.** A row new or changed is pushed `row`; a row gone, `removed`, with its brief
//!   as it is now; the summary only when it differs. A workstream new or changed is `changed`;
//!   one gone from the list, `removed`. A committed detail change also pushes its visible
//!   head, even at an equal timestamp. The task answers a subscribe from what it holds after
//!   its last read, so a snapshot and the pushes after it are the state. Pushes don't carry
//!   `more` (what is past the bounds, counted): the snapshot does.
//! - **Behind:** core's stale and failing scopes, then each enabled bridge the runtime finds
//!   degraded (◌ in DESIGN's Bridge states: degraded, or waiting for the keyring) or failed (✕).
//!   One needing its settings (●) isn't: its own card says so, and its scopes, gone stale, are
//!   behind through coverage.
//! - **Notices,** in the order they happened: the carry's (sent, failed, unknown, countdown
//!   started), and `arrived` for each row new to the Inbox that needs you, made at or after the
//!   read before. None for the first read: what is there at start isn't news. A notice's brief
//!   is the proposal as the read finds it. Apply Focus, quiet hours and the person's
//!   notification settings at this read. Never replay suppressed notices.
//! - **Activity** is held by nobody: every read drains what was queued (the proposals marked,
//!   and the items core named apart) and reads their items again, as they now stand: each once,
//!   oldest first, to push. A subscribe reads the newest page in that
//!   same job, so the page is exactly the state the next push starts from. An item no longer
//!   listed (its workstream archived) isn't pushed; the archiving itself tells every subscriber
//!   to take a fresh snapshot (`changes::Changes::activity_reset`).

use std::collections::{BTreeMap, HashMap, HashSet};

use armageddon_core::store::{CallError, NoticeAttention, Store, StoreError};
use armageddon_proto::local_api::activity::{
    ActivityFilter, ActivityItem, ActivityPage, ListActivity,
};
use armageddon_proto::local_api::bridges::Bridge;
use armageddon_proto::local_api::proposals::PAGE;
use armageddon_proto::local_api::proposals::{GetProposal, ProposalBrief};
use armageddon_proto::local_api::triage::NeedsYouEvent;
use armageddon_proto::local_api::workstreams::{ListWorkstreams, MAX_WORKSTREAMS, WorkstreamList};
use armageddon_proto::local_api::{
    ActivityId, Behind, Inbox, InboxChange, Lag, Notice, NoticeKind, ProposalId, Summary,
    WorkstreamId, WorkstreamsChange,
};
use armageddon_proto::{BridgeId, EventId, Timestamp};
use jiff::tz::TimeZone;

use crate::changes::{ActivityQueued, Changes, agents::Asks};

/// What one store job read. A part that couldn't be read holds the store's error, for the
/// log alone: the task drops that topic's state, which it can no longer vouch for
/// ([`Live::take`]).
pub struct Read {
    touched: HashSet<WorkstreamId>,
    pub at: jiff::Timestamp,
    schedule: Option<Schedule>,
    policy: Option<NoticeAttention>,
    asks: Asks,
    /// `None`: the proposals weren't marked. With the rows shown before that the Inbox no
    /// longer has, as they are now.
    pub inbox: Option<Result<(Inbox, Vec<ProposalBrief>), StoreError>>,
    /// `None`: the workstreams weren't marked.
    pub workstreams: Option<Result<WorkstreamList, StoreError>>,
    /// Also receives health transitions observed by the publisher before this
    /// read. All notices go through the same policy once, even on suppression.
    pub notices: Vec<Notice>,
    /// The Activity items of the proposals queued and those named, each once as it now stands,
    /// oldest first; those no longer listed left out. An error if any couldn't be read: the
    /// queue is taken, so what was read alone would leave a subscriber wrong without its
    /// knowing. `None`: nothing was queued, so nothing was read.
    pub activity: Option<Result<Vec<ActivityItem>, StoreError>>,
    /// Activity's newest page, when a subscribe asked for it.
    pub page: Option<Result<ActivityPage, CallError>>,
}

/// Reads what is marked, on the store's thread: the Inbox at `now` (with the rows of `shown`
/// it no longer has) when `inbox`, the workstream list when `workstreams`, and the queued
/// notices and Activity items always, with Activity's newest page when `page`. Each part apart:
/// one that fails leaves the others read. A notice whose proposal can't be read is logged and
/// left out.
pub fn read(
    store: &Store,
    changes: &Changes,
    now: jiff::Timestamp,
    shown: &[ProposalId],
    inbox: bool,
    workstreams: bool,
    page: bool,
) -> Read {
    let zone = TimeZone::system();
    let mut schedule = None;
    let mut policy = None;
    let asks = if inbox {
        changes.take_asks()
    } else {
        Asks::default()
    };
    let inbox = inbox.then(|| {
        // Core observes and permanently retires an elapsed interval here,
        // including at startup and after a clock rollback past its start.
        let inbox = store.inbox_in(now, &zone)?;
        schedule = Some(Schedule {
            next: store.next_attention_wake(now, &zone)?,
            zone: zone.clone(),
        });
        policy = Some(store.attention_for(None, now, &zone)?);
        let rows: HashSet<&ProposalId> = inbox.rows.iter().map(|r| &r.id).collect();
        let mut removed = Vec::new();
        for id in shown.iter().filter(|id| !rows.contains(id)) {
            if let Some(mut brief) = brief(store, id)? {
                brief.breaks_through = store.attention_for(Some(id), now, &zone)?.breaks_through;
                removed.push(brief);
            }
        }
        Ok((inbox, removed))
    });
    let touched = if workstreams {
        changes.take_touched()
    } else {
        Default::default()
    };
    let workstreams = workstreams.then(|| {
        let mut list = store.workstreams(&ListWorkstreams::default())?;
        list.fit();
        Ok(list)
    });
    let mut notices = Vec::new();
    for queued in changes.take_notices() {
        // The proposal might no longer be in the Inbox. Resolve its
        // current reason in this job too, before applying the same policy.
        let row = brief(store, &queued.proposal).and_then(|row| {
            let Some(mut row) = row else { return Ok(None) };
            let mut facts = store.attention_for(Some(&row.id), now, &zone)?;
            row.breaks_through = facts.breaks_through.take();
            policy.get_or_insert(facts);
            Ok(Some(row))
        });
        match row {
            Ok(Some(proposal)) => notices.push(Notice::about(queued.what, queued.at, proposal)),
            Ok(None) => {}
            Err(e) => tracing::error!(
                proposal = queued.proposal.as_str(),
                error = %e,
                "a notice's proposal couldn't be read; the notice is left out"
            ),
        }
    }
    let queued = changes.take_activity();
    let activity =
        (!queued.of.is_empty() || !queued.named.is_empty()).then(|| activity(store, queued));
    let page = page.then(|| {
        store.activity(&ListActivity {
            filter: ActivityFilter::All,
            archived: false,
            before: None,
            limit: Some(PAGE),
        })
    });
    Read {
        at: now,
        touched,
        schedule,
        policy,
        asks,
        inbox,
        workstreams,
        notices,
        activity,
        page,
    }
}

/// The items of `queued`, each once as it now stands (fit, as core reads them), oldest first;
/// none of an archived workstream. The first that can't be read fails the whole.
fn activity(store: &Store, queued: ActivityQueued) -> Result<Vec<ActivityItem>, StoreError> {
    let mut items: BTreeMap<ActivityId, ActivityItem> = BTreeMap::new();
    if !queued.of.is_empty() {
        let found = store.activity_of(&queued.of)?;
        items.extend(found.into_iter().map(|i| (i.id.clone(), i)));
    }
    for id in queued.named {
        if items.contains_key(&id) {
            continue;
        }
        if let Some(item) = store.activity_item(&id)? {
            items.insert(id, item);
        }
    }
    let mut items: Vec<ActivityItem> = items.into_values().collect();
    items.sort_by(|a, b| (a.at, &a.id).cmp(&(b.at, &b.id)));
    Ok(items)
}

/// A proposal's brief now; `None` if the store has no such proposal.
fn brief(store: &Store, id: &ProposalId) -> Result<Option<ProposalBrief>, StoreError> {
    match store.proposal(&GetProposal { id: id.clone() }) {
        Ok(proposal) => Ok(Some(proposal.brief)),
        Err(CallError::Store(e)) => Err(e),
        Err(CallError::Refused(_) | CallError::Random(_)) => Ok(None),
    }
}

/// The start of `now`'s day on the machine's calendar, and the start of the next.
pub fn day(now: jiff::Timestamp) -> (Timestamp, Option<jiff::Timestamp>) {
    let zoned = now.to_zoned_datetime(jiff::tz::TimeZone::system());
    let start = zoned.start_of_day().map_or(now, |z| z.timestamp());
    let next = zoned
        .tomorrow()
        .and_then(|z| z.start_of_day())
        .map(|z| z.timestamp())
        .ok();
    (start.into(), next)
}

/// What to push after a read, each topic's in order.
#[derive(Debug, Default)]
pub struct Pushes {
    pub inbox: Vec<InboxChange>,
    pub workstreams: Vec<WorkstreamsChange>,
    pub notices: Vec<Notice>,
    pub activity: Vec<ActivityItem>,
    /// The topics whose read failed: each subscriber is told to start again (`lagged`).
    pub lost: Lost,
}

/// Which topics re-read from the store a read failed: in [`Pushes`], those this read lost; in
/// [`Live`], those failing since, until a read of them succeeds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lost {
    pub inbox: bool,
    pub workstreams: bool,
    pub activity: bool,
}

struct Schedule {
    next: Option<Timestamp>,
    zone: TimeZone,
}

/// The `inbox` and `workstreams` topics as last pushed.
#[derive(Default)]
pub struct Live {
    schedule: Option<Schedule>,
    /// `None` before the first read of the proposals.
    inbox: Option<Inbox>,
    /// Core's summary as last read: the Inbox's, before the runtime's bridges are added.
    core: Summary,
    /// The enabled bridges the runtime finds behind.
    runtime: Vec<Behind>,
    /// `None` before the first read of the workstreams.
    workstreams: Option<WorkstreamList>,
    /// The previous read of the proposals: a row made at or after it is new.
    since: Option<jiff::Timestamp>,
    /// When the day turns, `decided_today` with it.
    next_midnight: Option<jiff::Timestamp>,
    /// The topics whose reads fail now: a failure is logged once, when it starts.
    failing: Lost,
}

impl Live {
    pub(super) fn next_attention_wake(&self) -> Option<Timestamp> {
        self.schedule.as_ref()?.next
    }

    /// Check before answering a subscriber too. A due timer can race a
    /// request, and moving the clock backwards need not wake a wall timer.
    pub(super) fn attention_changed(&self, now: jiff::Timestamp) -> bool {
        self.schedule.as_ref().is_some_and(|s| {
            self.since.is_some_and(|at| now < at)
                || s.next.is_some_and(|at| now >= at.as_jiff())
                || s.zone != TimeZone::system()
        })
    }

    /// The rows shown now.
    pub fn shown(&self) -> Vec<ProposalId> {
        self.inbox
            .iter()
            .flat_map(|i| i.rows.iter().map(|r| r.id.clone()))
            .collect()
    }

    pub fn next_midnight(&self) -> Option<jiff::Timestamp> {
        self.next_midnight
    }

    /// The Inbox as last read; `None` until a read succeeds. Never an unread state as empty.
    pub fn inbox(&self) -> Option<Inbox> {
        self.inbox.clone()
    }

    /// The workstreams as last read; `None` until a read succeeds.
    pub fn workstreams(&self) -> Option<WorkstreamList> {
        self.workstreams.clone()
    }

    /// Takes a read; gives what to push. The first good read of each topic pushes nothing:
    /// nobody has subscribed before it.
    ///
    /// A part that failed drops what is held of its topic, which the daemon can no longer vouch
    /// for, and is in [`Pushes::lost`]: its subscribers start again, and a subscribe is refused
    /// until a read succeeds. Logged once per failure, when it starts.
    ///
    /// The Inbox's and the workstreams' read is the whole topic, so one that succeeds ends their
    /// failure. Activity's drain reads only its new items, never the older one that may have
    /// failed: its failure ends only when its page reads ([`Live::activity_reads`]).
    pub fn take(&mut self, read: Read) -> Pushes {
        let mut pushes = Pushes {
            notices: read.notices,
            ..Pushes::default()
        };
        match read.activity {
            Some(Ok(items)) => pushes.activity = items,
            Some(Err(e)) => self.lose(Part::Activity, &e, &mut pushes.lost),
            None => {}
        }
        match read.inbox {
            Some(Ok((inbox, removed))) => {
                self.schedule = read.schedule;
                self.read_again(Part::Inbox);
                self.take_inbox(inbox, removed, read.asks, read.at, &mut pushes);
            }
            Some(Err(e)) => self.lose(Part::Inbox, &e, &mut pushes.lost),
            None => {}
        }
        match read.workstreams {
            Some(Ok(list)) => {
                self.read_again(Part::Workstreams);
                self.take_workstreams(list, &read.touched, &mut pushes);
            }
            Some(Err(e)) => self.lose(Part::Workstreams, &e, &mut pushes.lost),
            None => {}
        }
        pushes.notices = pushes
            .notices
            .into_iter()
            .filter_map(|notice| super::attention::show(notice, read.policy.as_ref()?))
            .collect();
        pushes.notices.sort_by_key(Notice::at);
        for notice in &mut pushes.notices {
            notice.fit();
        }
        pushes
    }

    /// A store job that failed whole, `inbox` and `workstreams` asked for: each part it was
    /// reading lost, Activity's always (its queue may be taken).
    pub fn lose_all(
        &mut self,
        inbox: bool,
        workstreams: bool,
        error: &dyn std::fmt::Display,
    ) -> Lost {
        let mut lost = Lost::default();
        self.lose(Part::Activity, error, &mut lost);
        if inbox {
            self.lose(Part::Inbox, error, &mut lost);
        }
        if workstreams {
            self.lose(Part::Workstreams, error, &mut lost);
        }
        lost
    }

    /// Activity's page was read for a subscribe: a failure, if there was one, has ended.
    pub fn activity_reads(&mut self) {
        self.read_again(Part::Activity);
    }

    /// Activity's page couldn't be read for a subscribe: Activity is lost, as when its drain
    /// fails.
    pub fn lose_activity(&mut self, error: &dyn std::fmt::Display) -> bool {
        let mut lost = Lost::default();
        self.lose(Part::Activity, error, &mut lost);
        lost.activity
    }

    /// `part`'s read failed: what is held of it dropped, its topic lost, logged if it is a
    /// failure's start.
    fn lose(&mut self, part: Part, error: &dyn std::fmt::Display, lost: &mut Lost) {
        let (failing, held) = match part {
            Part::Inbox => {
                self.inbox = None;
                self.schedule = None;
                (&mut self.failing.inbox, &mut lost.inbox)
            }
            Part::Workstreams => {
                self.workstreams = None;
                (&mut self.failing.workstreams, &mut lost.workstreams)
            }
            Part::Activity => (&mut self.failing.activity, &mut lost.activity),
        };
        *held = true;
        if !std::mem::replace(failing, true) {
            tracing::error!(
                error = %error,
                "{} couldn't be read; its subscribers are told to start again, and it is \
                 refused until it reads again",
                part.name()
            );
        }
    }

    /// `part` read: a failure, if there was one, has ended.
    fn read_again(&mut self, part: Part) {
        let failing = match part {
            Part::Inbox => &mut self.failing.inbox,
            Part::Workstreams => &mut self.failing.workstreams,
            Part::Activity => &mut self.failing.activity,
        };
        if std::mem::replace(failing, false) {
            tracing::info!("{} reads again", part.name());
        }
    }

    fn take_inbox(
        &mut self,
        read: Inbox,
        removed: Vec<ProposalBrief>,
        asks: Asks,
        at: jiff::Timestamp,
        pushes: &mut Pushes,
    ) {
        let (_, next_midnight) = day(at);
        self.next_midnight = next_midnight;
        let since = self.since.replace(at);
        self.core = read.summary.clone();
        let next = Inbox {
            summary: compose(&self.core, &self.runtime),
            ..read
        };
        let Some(old) = self.inbox.replace(next) else {
            return;
        };
        let Some(next) = &self.inbox else { return };
        // Only a snapshot carries the omitted counts. Reset on a change,
        // keeping the new snapshot for resubscribe and the diff for notices.
        // A displaced, still-waiting ask also has no final state to push.
        pushes.lost.inbox |= asks.lost
            || old.more != next.more
            || old.asks_more != next.asks_more
            || old.events_more != next.events_more
            || old.asks.iter().any(|a| {
                !next.asks.iter().any(|b| b.id == a.id)
                    && !asks.removed.iter().any(|b| b.id == a.id)
            });
        for ask in asks.removed {
            pushes
                .inbox
                .push(InboxChange::AskRemoved { ask: Box::new(ask) });
        }
        for ask in next.asks.iter().rev() {
            if !old.asks.contains(ask) {
                pushes.inbox.push(InboxChange::Ask {
                    ask: Box::new(ask.clone()),
                });
                if asks.asked.contains(&ask.id) {
                    pushes
                        .notices
                        .push(Notice::asked(ask.asked_at, ask.clone()));
                }
            }
        }
        for row in removed {
            pushes
                .inbox
                .push(InboxChange::Removed { row: Box::new(row) });
        }
        let old_rows: HashMap<&ProposalId, &ProposalBrief> =
            old.rows.iter().map(|r| (&r.id, r)).collect();
        // The oldest first, so a client that applies them in order ends with the newest.
        for row in next.rows.iter().rev() {
            match old_rows.get(&row.id) {
                Some(was) if *was == row => continue,
                Some(_) => {}
                None => {
                    // One counting down doesn't need you: its notice is `countdown_started`.
                    if row.needs_you && since.is_some_and(|s| row.created_at.as_jiff() >= s) {
                        pushes.notices.push(Notice::about(
                            NoticeKind::Arrived,
                            row.created_at,
                            row.clone(),
                        ));
                    }
                }
            }
            pushes.inbox.push(InboxChange::Row {
                row: Box::new(row.clone()),
            });
        }
        let next_events: HashSet<(&BridgeId, &EventId)> = next
            .events
            .iter()
            .map(|e| (&e.bridge, &e.event_id))
            .collect();
        for event in &old.events {
            if !next_events.contains(&(&event.bridge, &event.event_id)) {
                pushes.inbox.push(InboxChange::EventRemoved {
                    event: Box::new(event.clone()),
                });
            }
        }
        let old_events: HashMap<(&BridgeId, &EventId), &NeedsYouEvent> = old
            .events
            .iter()
            .map(|e| ((&e.bridge, &e.event_id), e))
            .collect();
        for event in next.events.iter().rev() {
            if old_events.get(&(&event.bridge, &event.event_id)) != Some(&event) {
                pushes.inbox.push(InboxChange::Event {
                    event: Box::new(event.clone()),
                });
            }
        }
        if next.summary != old.summary {
            pushes.inbox.push(InboxChange::Summary {
                summary: next.summary.clone(),
            });
        }
        for change in &mut pushes.inbox {
            change.fit();
        }
    }

    fn take_workstreams(
        &mut self,
        next: WorkstreamList,
        touched: &HashSet<WorkstreamId>,
        pushes: &mut Pushes,
    ) {
        let Some(old) = self.workstreams.replace(next) else {
            return;
        };
        let Some(next) = &self.workstreams else {
            return;
        };
        // As in the Inbox, no push can update the count of older entries.
        pushes.lost.workstreams |= touched.len() > MAX_WORKSTREAMS || old.more != next.more;
        // The board's foot: a workstream done or reopened, or a new week.
        if let Some(done) = next.done.filter(|_| old.done != next.done) {
            pushes.workstreams.push(WorkstreamsChange::Done { done });
        }
        let ids: HashSet<_> = next.workstreams.iter().map(|w| &w.id).collect();
        for gone in old.workstreams.iter().filter(|w| !ids.contains(&w.id)) {
            pushes.workstreams.push(WorkstreamsChange::Removed {
                id: gone.id.clone(),
            });
        }
        let old: HashMap<_, _> = old.workstreams.iter().map(|w| (&w.id, w)).collect();
        for head in next.workstreams.iter().rev() {
            if !touched.contains(&head.id) && old.get(&head.id).is_some_and(|was| *was == head) {
                continue;
            }
            let mut head = head.clone();
            head.fit();
            pushes
                .workstreams
                .push(WorkstreamsChange::Changed { workstream: head });
        }
    }

    /// The bridges the runtime finds behind, from their views: the summary pushed if that
    /// changes it.
    pub fn set_runtime(&mut self, bridges: &[&Bridge]) -> Option<InboxChange> {
        let runtime = runtime_behind(bridges);
        if runtime == self.runtime {
            return None;
        }
        self.runtime = runtime;
        let summary = compose(&self.core, &self.runtime);
        let inbox = self.inbox.as_mut()?;
        if inbox.summary == summary {
            return None;
        }
        inbox.summary = summary.clone();
        let mut change = InboxChange::Summary { summary };
        change.fit();
        Some(change)
    }
}

/// Core's summary with the runtime's bridges behind after its scopes, fitted.
fn compose(core: &Summary, runtime: &[Behind]) -> Summary {
    let mut summary = core.clone();
    summary.behind.extend(runtime.iter().cloned());
    summary.fit();
    summary
}

/// Each enabled bridge whose status is degraded or failed (DESIGN, Source health), by the one
/// mapping core's lapses are told by ([`super::settled::lag`]).
fn runtime_behind(bridges: &[&Bridge]) -> Vec<Behind> {
    bridges
        .iter()
        .filter(|b| b.enabled)
        .filter_map(|b| {
            let (lag, since) = super::settled::lag(&b.status)?;
            Some(Behind {
                bridge: b.id.clone(),
                lag: Lag::from(lag),
                scope: None,
                complete_until: None,
                since,
            })
        })
        .collect()
}

/// A topic re-read from the store.
#[derive(Clone, Copy)]
enum Part {
    Inbox,
    Workstreams,
    Activity,
}

impl Part {
    const fn name(self) -> &'static str {
        match self {
            Self::Inbox => "the Inbox",
            Self::Workstreams => "the workstreams",
            Self::Activity => "Activity",
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use serde_json::{Value, json};

    use super::*;

    /// The golden list's first bridge, with `status` and `enabled`.
    fn bridge(id: &str, status: Value, enabled: bool) -> Bridge {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../../fixtures/local_api/methods/bridges.list.json"
        ))
        .unwrap();
        let mut bridge = golden["response"]["result"]["bridges"][0].clone();
        bridge["id"] = json!(id);
        bridge["status"] = status;
        bridge["enabled"] = json!(enabled);
        serde_json::from_value(bridge).unwrap()
    }

    const SINCE: &str = "2026-12-15T10:00:00Z";

    /// A topic's snapshot in its golden, as `T`.
    fn snapshot<T: serde::de::DeserializeOwned>(golden: &str) -> T {
        let golden: Value = serde_json::from_str(golden).unwrap();
        serde_json::from_value(golden["response"]["result"]["snapshot"].clone()).unwrap()
    }

    /// The goldens' Inbox and workstreams, held.
    fn holding() -> Live {
        let mut live = Live::default();
        let pushes = live.take(Read {
            touched: Default::default(),
            asks: Default::default(),
            schedule: None,
            policy: None,
            at: jiff::Timestamp::now(),
            inbox: Some(Ok((
                snapshot(include_str!(
                    "../../../../fixtures/local_api/topics/inbox.json"
                )),
                Vec::new(),
            ))),
            workstreams: Some(Ok(snapshot(include_str!(
                "../../../../fixtures/local_api/topics/workstreams.json"
            )))),
            notices: Vec::new(),
            activity: None,
            page: None,
        });
        assert_eq!(pushes.lost, Lost::default());
        assert!(live.inbox().is_some() && live.workstreams().is_some());
        live
    }

    #[test]
    fn a_burst_of_detail_changes_past_the_list_bound_requests_one_fresh_snapshot() {
        let changes = Changes::new();
        let mut live = holding();
        let list = live.workstreams().unwrap();
        let ids: Vec<WorkstreamId> = (0..MAX_WORKSTREAMS + 10)
            .map(|n| format!("ws_{n:026}").parse().unwrap())
            .collect();
        changes.touch_workstreams(&ids);
        let touched = changes.take_touched();
        assert_eq!(touched.len(), MAX_WORKSTREAMS + 1);
        let mut pushes = Pushes::default();
        live.take_workstreams(list.clone(), &touched, &mut pushes);
        assert!(pushes.lost.workstreams);
        let mut next = Pushes::default();
        live.take_workstreams(list, &changes.take_touched(), &mut next);
        assert!(!next.lost.workstreams && next.workstreams.is_empty());
    }

    #[test]
    fn the_done_count_is_pushed_when_it_changes_and_only_then() {
        let mut live = holding();
        let mut list = live.workstreams().unwrap();
        let since: armageddon_proto::Timestamp = "2026-12-14T00:00:00Z".parse().unwrap();
        let done = |count| armageddon_proto::local_api::workstreams::DoneCount { count, since };
        let take = |live: &mut Live, list: &WorkstreamList| {
            let mut pushes = Pushes::default();
            live.take_workstreams(list.clone(), &HashSet::new(), &mut pushes);
            pushes.workstreams
        };
        list.done = Some(done(3));
        let pushed = take(&mut live, &list);
        assert!(
            matches!(&pushed[..], [WorkstreamsChange::Done { done: d }] if *d == done(3)),
            "{pushed:?}"
        );
        assert!(take(&mut live, &list).is_empty());
        // A new week: the same count from a later Monday.
        let monday: armageddon_proto::Timestamp = "2026-12-21T00:00:00Z".parse().unwrap();
        list.done = Some(armageddon_proto::local_api::workstreams::DoneCount {
            count: 3,
            since: monday,
        });
        let pushed = take(&mut live, &list);
        assert!(
            matches!(&pushed[..], [WorkstreamsChange::Done { done: d }] if d.since == monday),
            "{pushed:?}"
        );
    }

    #[test]
    fn a_store_job_that_fails_whole_loses_what_it_was_reading_and_activity() {
        let mut live = holding();
        let lost = live.lose_all(true, false, &"the store closed");
        assert_eq!(
            lost,
            Lost {
                inbox: true,
                workstreams: false,
                activity: true
            }
        );
        assert!(live.inbox().is_none());
        assert!(live.workstreams().is_some());
        // Failing still: lost again, each time, though logged once.
        let lost = live.lose_all(false, true, &"the store closed");
        assert_eq!(
            lost,
            Lost {
                inbox: false,
                workstreams: true,
                activity: true
            }
        );
        assert!(live.workstreams().is_none());
        assert_eq!(
            live.failing,
            Lost {
                inbox: true,
                workstreams: true,
                activity: true
            }
        );
    }

    #[test]
    fn activity_reads_again_only_when_its_page_does() {
        let mut live = holding();
        let drained = |activity| Read {
            touched: Default::default(),
            asks: Default::default(),
            schedule: None,
            policy: None,
            at: jiff::Timestamp::now(),
            inbox: None,
            workstreams: None,
            notices: Vec::new(),
            activity: Some(activity),
            page: None,
        };
        assert!(live.lose_activity(&"an item doesn't read"));
        // A drain of the new items reads; the old item still may not: still failing.
        let pushes = live.take(drained(Ok(Vec::new())));
        assert!(!pushes.lost.activity);
        assert!(live.failing.activity);
        // Its page reads: the failure has ended.
        live.activity_reads();
        assert!(!live.failing.activity);
        // A drain that fails starts one again.
        let pushes = live.take(drained(Err(StoreError::Sqlite(
            rusqlite::Error::InvalidQuery,
        ))));
        assert!(pushes.lost.activity && live.failing.activity);
    }

    #[test]
    fn a_bridge_is_behind_when_degraded_or_failed_and_enabled() {
        let cases = [
            (
                json!({"state": "degraded", "since": SINCE}),
                Some(Lag::Degraded),
            ),
            (
                json!({"state": "blocked", "since": SINCE, "reason": "keyring_unavailable"}),
                Some(Lag::Degraded),
            ),
            (
                json!({"state": "blocked", "since": SINCE, "reason": "token_missing"}),
                Some(Lag::Failed),
            ),
            (json!({"state": "error", "since": SINCE}), Some(Lag::Failed)),
            (json!({"state": "needs_settings", "since": SINCE}), None),
            (
                json!({"state": "unreachable", "since": SINCE, "failures": 3}),
                Some(Lag::Failed),
            ),
            (
                json!({"state": "removing", "since": SINCE}),
                Some(Lag::Failed),
            ),
            (
                json!({"state": "exited", "since": SINCE, "exit": {"kind": "code", "code": 2},
                       "started_at": SINCE, "said_hello": false}),
                Some(Lag::Failed),
            ),
            (json!({"state": "ok", "since": SINCE}), None),
            (json!({"state": "starting", "since": SINCE}), None),
            (json!({"state": "stopped", "since": SINCE}), None),
        ];
        for (status, lag) in cases {
            let on = bridge("b1", status.clone(), true);
            let got: Vec<Lag> = runtime_behind(&[&on]).iter().map(|b| b.lag).collect();
            assert_eq!(got, lag.into_iter().collect::<Vec<_>>(), "{status}");
            // Core's lapses are told by the same mapping: the two never disagree.
            let told: Vec<Lag> = super::super::settled::lag(&on.status)
                .map(|(lag, _)| Lag::from(lag))
                .into_iter()
                .collect();
            assert_eq!(got, told, "{status}");
            let off = bridge("b1", status.clone(), false);
            assert!(runtime_behind(&[&off]).is_empty(), "disabled: {status}");
        }
    }

    #[test]
    fn the_runtime_s_bridges_come_after_core_s_scopes_and_change_the_summary_once() {
        let mut live = Live::default();
        let at = jiff::Timestamp::now();
        let core_behind = Behind {
            bridge: "b2".parse().unwrap(),
            lag: Lag::Stale,
            scope: Some("dms".parse().unwrap()),
            complete_until: None,
            since: at.into(),
        };
        let inbox = Inbox::new(
            Vec::new(),
            0,
            Summary {
                behind: vec![core_behind.clone()],
                ..Summary::default()
            },
        );
        let read = Read {
            touched: Default::default(),
            asks: Default::default(),
            schedule: None,
            policy: None,
            at,
            inbox: Some(Ok((inbox, Vec::new()))),
            workstreams: None,
            notices: Vec::new(),
            activity: None,
            page: None,
        };
        assert!(
            live.take(read).inbox.is_empty(),
            "the first read pushes nothing"
        );
        let failing = bridge("b1", json!({"state": "error", "since": SINCE}), true);
        let Some(InboxChange::Summary { summary }) = live.set_runtime(&[&failing]) else {
            panic!("no summary pushed");
        };
        let bridges: Vec<&str> = summary.behind.iter().map(|b| b.bridge.as_str()).collect();
        assert_eq!(bridges, ["b2", "b1"]);
        assert_eq!(live.inbox().unwrap().summary, summary);
        assert!(live.set_runtime(&[&failing]).is_none(), "the same again");
    }

    #[test]
    fn a_day_starts_at_or_before_now_and_the_next_after_it() {
        let now = jiff::Timestamp::now();
        let (start, next) = day(now);
        let next = next.unwrap();
        assert!(start.as_jiff() <= now);
        assert!(next > now);
        assert!(next.duration_since(start.as_jiff()) <= jiff::SignedDuration::from_hours(25));
    }

    #[test]
    fn live_inbox_diffs_needs_you_events_and_summary() {
        let mut live = holding();
        let at = jiff::Timestamp::now();
        let mut inbox = live.inbox().unwrap();
        let base_needs_you = inbox.summary.needs_you;

        let ev1 = NeedsYouEvent {
            bridge: "slack".parse().unwrap(),
            event_id: "slack:msg:C1:1".parse().unwrap(),
            event_revision: 1,
            occurred_at: SINCE.parse().unwrap(),
            triaged_at: SINCE.parse().unwrap(),
            subject: "slack:msg:C1:1".parse().unwrap(),
            title: "Direct question".into(),
            summary: "Can you check PAY-42?".into(),
            workstream: None,
            reason: "Needs direct reply".into(),
            playbook: None,
            runs: Vec::new(),
        };

        let take = |live: &mut Live, inbox: &Inbox| {
            let mut pushes = Pushes::default();
            live.take_inbox(inbox.clone(), Vec::new(), Asks::default(), at, &mut pushes);
            pushes
        };

        // Appearing: emits InboxChange::Event and InboxChange::Summary with updated needs_you.
        inbox.events.push(ev1.clone());
        inbox.summary.needs_you = base_needs_you + 1;
        let pushes = take(&mut live, &inbox);
        assert!(!pushes.lost.inbox);
        assert_eq!(pushes.inbox.len(), 2, "{:?}", pushes.inbox);
        assert!(matches!(
            &pushes.inbox[0],
            InboxChange::Event { event } if **event == ev1
        ));
        assert!(matches!(
            &pushes.inbox[1],
            InboxChange::Summary { summary } if summary.needs_you == base_needs_you + 1
        ));

        // Identical read: emits nothing.
        let pushes = take(&mut live, &inbox);
        assert!(!pushes.lost.inbox);
        assert!(pushes.inbox.is_empty(), "{:?}", pushes.inbox);

        // Updated content for the same (bridge, event_id): emits InboxChange::Event only.
        let mut ev1_updated = ev1.clone();
        ev1_updated.event_revision = 2;
        ev1_updated.reason = "Escalated".into();
        inbox.events[0] = ev1_updated.clone();
        let pushes = take(&mut live, &inbox);
        assert!(!pushes.lost.inbox);
        assert_eq!(pushes.inbox.len(), 1, "{:?}", pushes.inbox);
        assert!(matches!(
            &pushes.inbox[0],
            InboxChange::Event { event } if **event == ev1_updated
        ));

        // Dismissed: emits InboxChange::EventRemoved and InboxChange::Summary with decremented needs_you.
        inbox.events.clear();
        inbox.summary.needs_you = base_needs_you;
        let pushes = take(&mut live, &inbox);
        assert!(!pushes.lost.inbox);
        assert_eq!(pushes.inbox.len(), 2, "{:?}", pushes.inbox);
        assert!(matches!(
            &pushes.inbox[0],
            InboxChange::EventRemoved { event } if **event == ev1_updated
        ));
        assert!(matches!(
            &pushes.inbox[1],
            InboxChange::Summary { summary } if summary.needs_you == base_needs_you
        ));

        // Omitted count change resets subscribers to a fresh snapshot.
        inbox.events_more = 1;
        let pushes = take(&mut live, &inbox);
        assert!(pushes.lost.inbox);
    }
}
