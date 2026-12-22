use super::{permission::*, *};
use armageddon_proto::text::is_escaped;
use std::sync::mpsc;

/// Nothing of this may leave the app.
const SECRET: &str = "Zebra <b>\u{202e}";

/// A window in the background, and a time that passes only when told.
struct Desk {
    state: State,
    watch: Watch,
    start: Instant,
    seen: Option<Instant>,
}

impl Desk {
    fn new(state: State) -> Self {
        Self {
            watch: Watch::new(&state),
            state,
            start: Instant::now(),
            seen: None,
        }
    }
    fn at(&self, ms: u64) -> Instant {
        self.start + Duration::from_millis(ms)
    }
    fn propose(&mut self, ms: u64, change: Change, status: Status) -> Id {
        let id = propose(&mut self.state, change, status);
        self.watch.update(&self.state, self.at(ms));
        id
    }
    fn say(&mut self, ms: u64, stream: Id, author: &str) {
        self.state
            .message(stream, author, SECRET.into(), vec![], None);
        self.watch.update(&self.state, self.at(ms));
    }
    fn settle(&mut self, ms: u64, id: Id, status: Status) {
        let row = self.state.proposals.iter_mut().find(|p| p.id == id);
        settle(row.unwrap(), status);
        self.watch.update(&self.state, self.at(ms));
    }
    fn look(&mut self, ms: u64) -> Option<(String, String, bool)> {
        let now = self.at(ms);
        let banner = self.watch.banner(now, self.seen)?;
        self.watch.shown(now);
        Some((banner.title, banner.body, banner.sound))
    }
}

/// Two workstreams.
fn workspace() -> State {
    let mut s = State::default();
    for _ in 0..2 {
        let id = s.id();
        s.streams.push(Workspace {
            id,
            ..Default::default()
        });
    }
    s
}

fn settle(p: &mut Proposal, status: Status) {
    p.status = status;
    p.undelivered = p.failed_send();
}

fn propose(s: &mut State, change: Change, status: Status) -> Id {
    let id = s.propose(Proposal {
        stream: 1,
        change,
        target: SECRET.into(),
        body: SECRET.into(),
        note: SECRET.into(),
        ..Default::default()
    });
    settle(s.proposals.last_mut().unwrap(), status);
    id
}

/// A subagent that asked something and ended.
fn ask(s: &mut State, stream: Id) {
    let text = subagent_question("Trace", SECRET);
    s.message(stream, "Question", text, vec![], None);
    let id = s.id();
    s.tasks.push(Task {
        id,
        stream,
        role: "Subagent".into(),
        label: "Trace".into(),
        status: "Completed".into(),
        question: Some(SECRET.into()),
        session: Some(LeadSession {
            id: uuid::Uuid::nil(),
            through: 0,
        }),
        ..Default::default()
    });
}

fn reply() -> Change {
    Change::Action("message.reply".into())
}

fn told(title: &str, body: &str, sound: bool) -> Option<(String, String, bool)> {
    Some((title.into(), body.into(), sound))
}

#[test]
fn whatever_needs_the_person_is_told_in_the_apps_own_words() {
    for (change, status, title, body, sound) in [
        (
            Change::Create,
            Status::Pending,
            "New proposal",
            "Review it in Proposals",
            false,
        ),
        (
            reply(),
            Status::Pending,
            "New proposal",
            "Review it in Proposals",
            false,
        ),
        (
            Change::Permission(7),
            Status::Pending,
            "Permission needed",
            "An agent is paused until you answer",
            true,
        ),
        (
            reply(),
            Status::Countdown(9),
            "Countdown started",
            "Review it in Proposals before it sends",
            false,
        ),
        (
            reply(),
            Status::Failed,
            "Action didn’t go through",
            "Review it in Proposals",
            false,
        ),
        (
            Change::Push,
            Status::Failed,
            "Action didn’t go through",
            "Review it in Proposals",
            false,
        ),
        (
            Change::Push,
            Status::Unknown,
            "Action unconfirmed",
            "Check the outcome in Proposals",
            false,
        ),
        (
            Change::Tool("mcp:x".into()),
            Status::Unknown,
            "Action unconfirmed",
            "Check the outcome in Proposals",
            false,
        ),
    ] {
        let mut desk = Desk::new(workspace());
        desk.propose(0, change, status);
        assert_eq!(desk.look(999), None);
        assert_eq!(desk.look(1000), told(title, body, sound));
        assert_eq!(desk.look(90_000), None);
    }
    let question = told("An agent has a question", "Open Armageddon to answer", true);
    let mut desk = Desk::new(workspace());
    desk.say(0, 1, "Question");
    assert_eq!(desk.look(1000), question);
    let mut desk = Desk::new(workspace());
    ask(&mut desk.state, 1);
    desk.watch.update(&desk.state, desk.at(0));
    assert_eq!(desk.look(1000), question);

    for need in [
        Need::Permission,
        Need::Question,
        Need::Countdown,
        Need::Unconfirmed,
        Need::Failed,
        Need::Review,
    ] {
        for n in [1, 2, 120] {
            for words in need.words(n) {
                assert!((1..100).contains(&words.len()) && !words.contains(['{', '<', '&']));
                assert!(!words.chars().any(is_escaped));
            }
        }
    }
}

#[test]
fn what_needs_nobody_stays_quiet() {
    let mut desk = Desk::new(workspace());
    for status in [
        Status::Approved,
        Status::Rejected,
        Status::Superseded,
        Status::Withdrawn,
        Status::Sending,
        Status::Sent,
    ] {
        desk.propose(0, reply(), status);
    }
    desk.propose(0, Change::Read("search".into()), Status::Failed);
    desk.propose(0, Change::Tool("Bash".into()), Status::Failed);
    propose(&mut desk.state, reply(), Status::Failed);
    let aside = desk.state.proposals.last_mut().unwrap();
    aside.undelivered = false;
    // Nobody can answer in a workstream that is archived.
    desk.state.streams[1].archived = true;
    desk.say(0, 2, "Question");
    for author in ["Lead", "Subagent", "Bridge", "Proposal", "System", "Wake"] {
        desk.say(0, 1, author);
    }
    assert_eq!(desk.look(90_000), None);
}

/// They were news in v0.3.0.
#[test]
fn what_an_import_brings_is_no_news() {
    let mut desk = Desk::new(workspace());
    let old = |change, status| Proposal {
        stream: 1,
        change,
        status,
        payload: serde_json::json!({"v03":true}),
        ..Default::default()
    };
    desk.state.propose(old(Change::Create, Status::Pending));
    let id = desk.state.propose(old(reply(), Status::Unknown));
    desk.watch.update(&desk.state, desk.at(0));
    assert_eq!(desk.look(90_000), None);
    // Its bridge is back and says what became of it.
    desk.settle(100_000, id, Status::Failed);
    assert_eq!(desk.state.waiting().len(), 2);
    assert_eq!(desk.look(190_000), None);
}

#[test]
fn what_waited_at_the_start_is_no_news_until_it_changes() {
    let mut s = workspace();
    propose(&mut s, Change::Create, Status::Pending);
    propose(&mut s, reply(), Status::Failed);
    let countdown = propose(&mut s, reply(), Status::Countdown(9));
    let unconfirmed = propose(&mut s, Change::Push, Status::Unknown);
    s.message(1, "Question", SECRET.into(), vec![], None);
    let mut desk = Desk::new(s);
    // Progress of an agent is published several times a second.
    desk.say(0, 1, "Lead");
    assert_eq!(desk.look(90_000), None);
    desk.settle(100_000, countdown, Status::Failed);
    desk.settle(100_000, unconfirmed, Status::Sent);
    let failed = told("Action didn’t go through", "Review it in Proposals", false);
    assert_eq!(desk.look(101_000), failed);
    // Another try that fails is another outcome.
    desk.settle(200_000, countdown, Status::Sending);
    desk.settle(201_000, countdown, Status::Failed);
    assert_eq!(desk.look(202_000), failed);
}

#[test]
fn a_burst_is_one_notification_and_the_urgent_waits_least() {
    let mut desk = Desk::new(workspace());
    for ms in [0, 300, 900] {
        desk.propose(ms, reply(), Status::Pending);
    }
    let review = |n| {
        told(
            &format!("{n} new proposals"),
            "Review them in Proposals",
            false,
        )
    };
    assert_eq!(desk.look(1000), review(3));
    // A Lead writes one draft after the other.
    desk.propose(8000, reply(), Status::Pending);
    desk.propose(16_000, reply(), Status::Pending);
    assert_eq!(desk.look(30_999), None);
    assert_eq!(desk.look(31_000), review(2));
    desk.propose(32_000, reply(), Status::Pending);
    desk.propose(33_000, Change::Permission(7), Status::Pending);
    assert_eq!(desk.look(40_999), None);
    assert_eq!(
        desk.look(41_000),
        told("Permission needed", "Also a new proposal", true)
    );
    desk.propose(42_000, reply(), Status::Countdown(9));
    desk.propose(42_000, Change::Push, Status::Unknown);
    desk.propose(42_000, reply(), Status::Failed);
    desk.propose(42_000, reply(), Status::Failed);
    desk.say(42_000, 1, "Question");
    let body = "Also a countdown, an unconfirmed action and 2 failed actions";
    assert_eq!(
        desk.look(43_000),
        told("An agent has a question", body, true)
    );
}

#[test]
fn only_a_frame_drawn_with_the_focus_since_then_counts() {
    let mut desk = Desk::new(workspace());
    desk.propose(0, Change::Permission(7), Status::Pending);
    desk.seen = Some(desk.at(16));
    assert_eq!(desk.look(1000), None);
    assert_eq!(desk.look(90_000), None);
    // Hidden since then, so the window doesn't learn that it lost the focus.
    let proposal = told("New proposal", "Review it in Proposals", false);
    desk.propose(100_000, reply(), Status::Pending);
    assert_eq!(desk.look(101_000), proposal);
    // Whoever has looked at the window is told about the next one at once.
    desk.seen = Some(desk.at(105_000));
    desk.propose(106_000, reply(), Status::Pending);
    assert_eq!(desk.look(107_000), proposal);
}

#[test]
fn what_is_settled_in_time_is_not_told() {
    let mut desk = Desk::new(workspace());
    let read = desk.propose(0, Change::Permission(7), Status::Pending);
    let timer = desk.propose(0, reply(), Status::Countdown(9));
    desk.say(0, 1, "Question");
    desk.say(0, 2, "Question");
    desk.settle(400, read, Status::Superseded);
    desk.settle(500, timer, Status::Pending);
    desk.say(500, 1, "You");
    desk.say(500, 2, "You");
    // The timer was interrupted, so it waits for the person now.
    assert_eq!(desk.look(1000), None);
    assert_eq!(
        desk.look(1500),
        told("New proposal", "Review it in Proposals", false)
    );
}

/// A notifier whose window has never been drawn, and what it shows.
fn notifier(closing: &Arc<AtomicBool>, again: bool) -> (Notifier, mpsc::Receiver<String>) {
    let (send, shown) = mpsc::channel();
    let show = Box::new(move |banner: &Banner, _: &AtomicBool| {
        send.send(banner.title.clone()).unwrap();
        again
    });
    let s = State::default();
    let notifier = Notifier::start(Context::default(), &s, closing.clone(), show);
    (notifier.unwrap(), shown)
}

fn news() -> Arc<State> {
    let mut s = State::default();
    propose(&mut s, reply(), Status::Pending);
    s.into()
}

#[test]
fn after_the_person_allowed_notifications_it_is_shown_once_more() {
    let (notifier, shown) = notifier(&Arc::default(), true);
    notifier.update(&news());
    for _ in 0..2 {
        let title = shown.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(title, "New proposal");
    }
    drop(notifier);
    assert_eq!(shown.iter().count(), 0);
}

#[test]
fn nothing_is_shown_while_the_app_closes() {
    let closing = Arc::new(AtomicBool::new(false));
    let (notifier, shown) = notifier(&closing, false);
    closing.store(true, Ordering::Release);
    notifier.update(&news());
    // The thread ends by itself.
    let ended = Err(mpsc::RecvTimeoutError::Disconnected);
    assert_eq!(shown.recv_timeout(Duration::from_secs(10)), ended);
}

fn banner(sound: bool) -> Banner {
    Banner {
        title: "New proposal".into(),
        body: String::new(),
        sound,
        deadline: Instant::now() + Duration::from_secs(10),
    }
}

#[test]
fn a_sound_needs_the_permission_and_the_setting_of_the_system() {
    for (wanted, set) in [(true, true), (true, false), (false, true)] {
        let granted = |send: mpsc::SyncSender<_>| {
            send.try_send(Permission::Granted { sound: set }).unwrap();
        };
        let allowed = banner(wanted).allowed(&AtomicBool::new(false), granted, |_| panic!());
        let sound = wanted && set;
        assert_eq!(allowed, Allowed::Yes { sound });
    }
    let denied = |send: mpsc::SyncSender<_>| send.try_send(Permission::Denied).unwrap();
    let allowed = banner(true).allowed(&AtomicBool::new(false), denied, |_| panic!());
    assert_eq!(allowed, Allowed::No);
}

#[test]
fn the_first_notification_asks_for_permission_and_waits_for_the_answer() {
    let unasked = |send: mpsc::SyncSender<_>| send.try_send(Permission::Unasked).unwrap();
    let closed = AtomicBool::new(false);
    for (answer, allowed) in [
        (Some(true), Allowed::JustNow),
        (Some(false), Allowed::No),
        (None, Allowed::No),
    ] {
        let ask = |send: mpsc::SyncSender<_>| {
            if let Some(answer) = answer {
                send.try_send(answer).unwrap();
            }
        };
        assert_eq!(banner(true).allowed(&closed, unasked, ask), allowed);
    }
    // A person may take longer than the system.
    let mut banner = banner(true);
    banner.deadline = Instant::now() + Duration::from_secs(1);
    let late = |send: mpsc::SyncSender<_>| {
        let answer = banner.deadline + Duration::from_millis(100);
        thread::spawn(move || {
            thread::sleep(answer.saturating_duration_since(Instant::now()));
            send.try_send(true).unwrap();
        });
    };
    assert_eq!(banner.allowed(&closed, unasked, late), Allowed::JustNow);
}

#[test]
fn missing_and_late_replies_show_nothing() {
    let mut banner = banner(true);
    let granted = || Permission::Granted { sound: true };
    let closed = AtomicBool::new(false);
    assert_eq!(banner.allowed(&closed, drop, |_| panic!()), Allowed::No);
    let closes = |send: mpsc::SyncSender<_>| {
        closed.store(true, Ordering::Release);
        send.try_send(granted()).unwrap();
    };
    assert_eq!(banner.allowed(&closed, closes, |_| panic!()), Allowed::No);
    let closed = AtomicBool::new(false);
    banner.deadline = Instant::now();
    let mut late = None;
    let stalls = |send| late = Some(send);
    assert_eq!(banner.allowed(&closed, stalls, |_| panic!()), Allowed::No);
    assert!(late.unwrap().try_send(granted()).is_err());
}
