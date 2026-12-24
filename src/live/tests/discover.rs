//! The page before a search for the person's work, and the ways to it.
use super::*;
use crate::{
    discovery::{Discovery, Purpose, Stage},
    history::Gap,
    scans::Window,
    setup::Readiness,
};
use domain::Time;

const DAY: Time = 86_400;

/// Two accounts with an event from yesterday each. All of the last 30 days is here.
pub(super) fn accounts() -> State {
    let now = domain::now();
    let mut s = State {
        next: 20,
        readiness: Readiness::Ready,
        ..state()
    };
    for (id, source) in [(8, Source::GitLab), (9, Source::Slack)] {
        let mut c = Connection {
            id,
            source,
            name: source.name().into(),
            account: "me".into(),
            enabled: true,
            scopes: vec!["#one".into()],
            ..Default::default()
        };
        c.prepare_scans(now - DAY, false);
        c.signed_in(now - DAY);
        c.history.from = Some(now - 30 * DAY);
        for (scope, watch) in &c.watches {
            let past = c.history.scopes.entry(scope.clone()).or_default();
            let (from, to) = (now - 30 * DAY, watch.watched_since());
            past.cover(Window { from, to });
        }
        s.connections.push(c);
        s.events.push(domain::Event {
            id: id + 10,
            connection: id,
            source,
            data: Delivery {
                title: format!("From {}", source.name()),
                at: now - DAY,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });
    }
    s
}

/// What the page has asked for, in words. Commands can hold secrets, so they have none of their
/// own.
pub(super) fn told(h: &Harness) -> Vec<String> {
    let days = |from: &Time| (domain::now() - from + 60) / DAY;
    let told = |c: &Command| match c {
        Command::CheckAgent => "CheckAgent".into(),
        Command::FindWork { sources, from } => format!("FindWork {sources:?} {}", days(from)),
        Command::Import(id, back) => format!("Import {id} {back:?}"),
        Command::FindRelated { stream, text } => format!("FindRelated {stream:?} {text}"),
        Command::EditReview {
            id,
            revision,
            changes,
        } => format!("Edit {id}@{revision} {changes:?}"),
        Command::UndoReview { id, revision } => format!("Undo {id}@{revision}"),
        Command::AskReview { id, text } => format!("Ask {id} {text}"),
        Command::WidenReview { id, revision, from } => {
            format!("Widen {id}@{revision} {}", days(from))
        }
        Command::RetryReview(id) => format!("Retry {id}"),
        Command::StopReview(id) => format!("Stop {id}"),
        Command::CloseReview(id) => format!("Close {id}"),
        Command::ConfirmReview { id, revision } => format!("Confirm {id}@{revision}"),
        _ => "Something else".into(),
    };
    h.commands.iter().map(told).collect()
}

fn open(s: State) -> Harness {
    let mut h = Harness::new(s);
    h.live.go(Discover);
    h.frame(vec![]);
    h
}
/// The title of the page has the same words as its button, which comes last.
fn press(h: &mut Harness) {
    let labels = h.frame(vec![]).into_iter();
    let mut all = labels.filter(|(text, _)| text == "Discover my work");
    let at = all.next_back().unwrap().1;
    h.click(at);
}
fn texts(h: &mut Harness) -> Vec<String> {
    h.frame(vec![]).into_iter().map(|(text, _)| text).collect()
}
fn has(h: &mut Harness, text: &str) -> bool {
    texts(h).iter().any(|t| t == text)
}
fn has_part(h: &mut Harness, part: &str) -> bool {
    texts(h).iter().any(|t| t.contains(part))
}

#[test]
fn a_search_names_the_checked_accounts_and_its_period() {
    let mut h = open(accounts());
    // It has asked for the state of Claude Code once, when it opened.
    h.frame(vec![]);
    assert_eq!(told(&h), ["CheckAgent"]);
    h.commands.clear();
    assert!(has(&mut h, "1 event  ·  Ready"));

    h.label("Slack");
    assert!(h.commands.is_empty());
    h.label("Last 14 days");
    h.label("Last 7 days");
    press(&mut h);
    assert_eq!(told(&h), ["FindWork [8] 7"]);

    // The answer takes a moment, and a second click asks for nothing more.
    press(&mut h);
    assert_eq!(h.commands.len(), 1);
    // None at all would mean every account.
    h.state.notice = "Disk full".into();
    h.label("GitLab");
    press(&mut h);
    assert_eq!(h.commands.len(), 1);
}

#[test]
fn the_default_period_is_two_weeks_with_every_account_named() {
    let mut h = open(accounts());
    h.commands.clear();
    press(&mut h);
    assert_eq!(told(&h), ["FindWork [8, 9] 14"]);
}

#[test]
fn a_claude_code_that_is_not_signed_in_can_be_tried_again() {
    let mut s = accounts();
    s.readiness = Readiness::Not("Sign in to Claude Code first.".into());
    let mut h = open(s);
    assert!(has(&mut h, "Sign in to Claude Code first."));
    assert!(
        texts(&mut h)
            .iter()
            .filter(|t| *t == "Discover my work")
            .count()
            == 1
    );
    h.commands.clear();
    h.label("Try again");
    assert_eq!(told(&h), ["CheckAgent"]);

    // While it looks, nothing can start. The title has the same words as the button.
    h.commands.clear();
    h.state.readiness = Readiness::Checking;
    press(&mut h);
    assert!(h.commands.is_empty());

    // One that can't tell says so, and that is no reason to stop.
    h.state.readiness = Readiness::Unsure("This version can’t say if it is signed in.".into());
    assert!(has(&mut h, "This version can’t say if it is signed in."));
    press(&mut h);
    assert!(matches!(h.commands.as_slice(), [Command::FindWork { .. }]));
}

#[test]
fn what_is_missing_shows_and_does_not_stop_a_search() {
    let mut s = accounts();
    let now = domain::now();
    let window = Window {
        from: now - 9 * DAY,
        to: now - 7 * DAY,
    };
    let mut past = crate::history::Past::default();
    past.cover(Window {
        from: now - 30 * DAY,
        to: window.from,
    });
    past.cover(Window {
        from: window.to,
        to: now - DAY,
    });
    past.gaps.push(Gap {
        window,
        why: "Too many".into(),
        lost: false,
    });
    for p in s.connections[1].history.scopes.values_mut() {
        *p = past.clone();
    }
    let mut h = open(s);
    let day = |at| crate::live::shape::date(at, now);
    let gap = format!("Without {} – {}", day(window.from), day(window.to));
    assert!(has_part(&mut h, &gap));
    assert!(has(&mut h, "Some events from Slack may be missing."));
    // It is older than this period.
    h.label("Last 14 days");
    h.label("Last 24 hours");
    assert!(!has_part(&mut h, "Without"));
    assert!(!has_part(&mut h, "may be missing"));
    h.label("Last 24 hours");
    h.label("Last 90 days");
    // Nothing was imported from before those 30 days.
    assert!(has_part(&mut h, "Since"));
    h.commands.clear();
    press(&mut h);
    assert_eq!(told(&h), ["FindWork [8, 9] 90"]);
    h.commands.clear();
    h.label("Try again");
    assert_eq!(told(&h), ["Import 9 Now"]);
}

#[test]
fn a_typed_date_counts_when_the_search_starts_right_away() {
    let mut h = open(accounts());
    h.commands.clear();
    h.label("Last 14 days");
    h.label("Custom date");
    let day = chrono::Local::now().date_naive() - chrono::Days::new(60);
    h.write(&day.to_string());
    press(&mut h);
    let [Command::FindWork { from, .. }] = h.commands.as_slice() else {
        panic!("{:?}", told(&h));
    };
    let days = (domain::now() - from) / DAY;
    assert!((59..=61).contains(&days), "it looks {days} days back");
}

#[test]
fn a_check_of_claude_code_shows() {
    // Three dots more than there are on the page anyway.
    let dots = |h: &mut Harness| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
            ..Default::default()
        };
        let mut out = h
            .ctx
            .run_ui(input, |ui| h.live.show(ui, &h.state, &mut |_| {}));
        out.textures_delta.clear();
        let circles = out.shapes.iter().filter_map(|s| match &s.shape {
            Shape::Circle(c) if c.center.x > 264. => Some(c.radius),
            _ => None,
        });
        circles.filter(|radius| *radius < 3.).count()
    };
    let mut h = open(accounts());
    let ready = dots(&mut h);
    for state in [Readiness::Unknown, Readiness::Checking] {
        h.state.readiness = state;
        assert_eq!(dots(&mut h), ready + 3);
    }
}

#[test]
fn without_events_it_offers_to_import_older_ones() {
    let mut s = accounts();
    s.events = Default::default();
    for c in &mut s.connections {
        c.history = Default::default();
        c.signed_in(domain::now() - 60);
    }
    let mut h = open(s);
    assert!(has(&mut h, "There are no events from this period."));
    h.commands.clear();
    h.label("GitLab");
    h.label("Import older events");
    assert_eq!(told(&h), ["Import 9 Days(14)"]);

    let mut h = open(State::default());
    h.label("Connect bridge");
    assert_eq!(h.live.screen, Bridges);
}

fn review(id: Id, purpose: Purpose, stage: Stage) -> Discovery {
    Discovery {
        id,
        revision: 1,
        purpose,
        stage,
        ..Default::default()
    }
}

#[test]
fn proposals_home_and_the_empty_chat_lead_to_it() {
    let mut s = accounts();
    s.streams = Default::default();
    let mut h = Harness::new(s);
    for from in [Queue, Home, Chat(0)] {
        h.live.go(from);
        h.label("Discover my work");
        assert_eq!(h.live.screen, Discover, "{from:?}");
        // The arrow leads back to where it was opened.
        h.click(pos2(264. + 32., 34.));
        assert_eq!(h.live.screen, from);
        // Also after a look at Settings.
        h.live.go(Discover);
        h.live.go(Bridges);
        h.label("Back to workspace");
        assert_eq!(h.live.screen, Discover);
        h.click(pos2(264. + 32., 34.));
        assert_eq!(h.live.screen, from);
    }
    // Without a bridge there is nothing to discover.
    let mut h = Harness::new(State::default());
    for from in [Queue, Home, Chat(0)] {
        h.live.go(from);
        assert!(!has(&mut h, "Discover my work"), "{from:?}");
    }
}

#[test]
fn an_open_review_has_a_row_and_goes_before_a_new_search() {
    let mut s = accounts();
    s.reviews.push(review(20, Purpose::Work, Stage::Searching));
    s.reviews.push(Discovery {
        request: "payment retries".into(),
        ..review(21, Purpose::Related(Some(5)), Stage::Ready)
    });
    s.reviews.push(review(22, Purpose::Work, Stage::Closed));
    let mut h = Harness::new(s);
    h.live.go(Queue);
    let all = texts(&mut h);
    for text in [
        "Workstreams",
        "Searching…",
        "Nothing found",
        "payment retries",
    ] {
        assert!(all.iter().any(|t| t == text), "{text}: {all:?}");
    }
    assert!(!all.iter().any(|t| t == "All caught up"));
    h.label("payment retries");
    assert_eq!(h.live.screen, Drafts(21));
    h.live.go(Queue);
    h.label("Discover my work");
    assert_eq!(h.live.screen, Drafts(20));
    // The page of options makes way for it, too, and a search that found nothing doesn't.
    h.live.go(Discover);
    h.frame(vec![]);
    assert_eq!(h.live.screen, Drafts(20));
    h.state.reviews[0].stage = Stage::Ready;
    h.live.go(Discover);
    h.frame(vec![]);
    assert_eq!(h.live.screen, Discover);
}

#[test]
fn a_workstream_can_look_for_related_events() {
    let mut s = accounts();
    s.events[0].links = vec![5];
    let mut h = Harness::new(s);
    h.live.go(Events(Some(5)));
    h.label("Find related events");
    h.frame(vec![Event::Text("payment retries".into())]);
    // Escape closes the field, and it can be opened again.
    h.frame(vec![key(Key::Escape)]);
    h.label("Find related events");
    h.frame(vec![Event::Text("payment retries".into())]);
    h.frame(vec![key(Key::Enter)]);
    assert_eq!(told(&h), ["FindRelated Some(5) payment retries"]);
    // A refusal keeps what was typed.
    h.state.notice = "A search is still running.".into();
    h.frame(vec![]);
    h.state.notice.clear();
    h.label("Find");
    assert_eq!(h.commands.len(), 2);
    // Somebody else's search doesn't open here.
    h.state
        .reviews
        .push(review(20, Purpose::Related(None), Stage::Searching));
    h.frame(vec![]);
    assert_eq!(h.live.screen, Events(Some(5)));
    let its = review(21, Purpose::Related(Some(5)), Stage::Searching);
    h.state.reviews.push(its);
    h.frame(vec![]);
    assert_eq!(h.live.screen, Drafts(21));
    // It belongs to the workstream, and so does the way back.
    h.click(pos2(264. + 32., 34.));
    assert_eq!(h.live.screen, Chat(5));

    // The words are optional, and a workstream without events has the way as well.
    h.state.events[0].links.clear();
    h.live.go(Events(Some(5)));
    h.label("Find related events");
    h.label("Find");
    assert_eq!(told(&h).last().unwrap(), "FindRelated Some(5) ");
    // An archived one gets nothing more.
    h.state.streams[0].archived = true;
    h.live.go(Chat(5));
    h.live.go(Events(Some(5)));
    assert!(!has(&mut h, "Find related events"));
}

#[test]
fn a_notice_from_before_is_no_refusal_of_a_search() {
    let mut s = accounts();
    s.notice = "GitLab could not be reached.".into();
    let mut h = Harness::new(s);
    h.live.go(Events(Some(5)));
    h.label("Find related events");
    h.label("Find");
    // The coordinator needs longer than a frame, and then the old notice is gone.
    h.label("Find");
    assert_eq!(told(&h), ["FindRelated Some(5) "]);
    let notice = std::mem::take(&mut h.state.notice);
    let its = review(21, Purpose::Related(Some(5)), Stage::Searching);
    h.state.reviews.push(its);
    h.frame(vec![]);
    assert_eq!(h.live.screen, Drafts(21));

    // The same words can also be the answer, when nothing else comes.
    h.state.notice = notice;
    h.commands.clear();
    h.live.go(Events(Some(5)));
    h.label("Find related events");
    h.label("Find");
    for _ in 0..150 {
        h.frame(vec![]);
    }
    h.label("Find");
    assert_eq!(h.commands.len(), 2);

    h.live.go(Discover);
    h.frame(vec![]);
    h.commands.clear();
    press(&mut h);
    press(&mut h);
    assert_eq!(told(&h), ["FindWork [8, 9] 14"]);
}

#[test]
fn the_wheel_scrolls_many_accounts_to_the_last_and_back() {
    // From one edge of the list to the other.
    for dx in [-245., 0., 245.] {
        let mut s = accounts();
        for n in 0..10 {
            let mut c = s.connections[0].clone();
            (c.id, c.name) = (100 + n, format!("Account {n}"));
            s.connections.push(c);
        }
        let mut h = open(s);
        h.size = vec2(960., 650.);
        let title = composer::field(&mut h, "What have you been working on?").text;
        let first = composer::field(&mut h, "GitLab");
        first.assert_all_shows();
        let last = composer::field(&mut h, "Account 9");
        assert!(last.text.top() > last.clip.bottom(), "{}", last.text);

        let at = pos2(title.center().x + dx, first.text.center().y);
        h.wheel(at, -5000.);
        let last = composer::field(&mut h, "Account 9");
        last.assert_all_shows();
        assert!(h.live.discover.without.is_empty());
        h.click(last.text.center());
        assert!(h.live.discover.without.iter().eq([&109]));

        h.wheel(at, 5000.);
        assert_eq!(composer::field(&mut h, "GitLab").text, first.text);
    }
}
