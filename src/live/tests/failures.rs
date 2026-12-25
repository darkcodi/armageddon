//! Where the window says why a turn failed. Only what a person can read without scrolling counts.
use super::*;
use domain::Task;

const WHY: &str = "You've hit your limit · resets 9pm (Europe/Berlin)";
const BANNER: &str = "Lead failed · You've hit your limit · resets 9pm (Europe/Berlin)";
/// The smallest window, the usual one and a large one.
pub(crate) const SIZES: [Vec2; 3] = [vec2(960., 650.), vec2(1220., 850.), vec2(1920., 1080.)];

/// What is written on the screen, from top to bottom, and the middle of each text.
pub(crate) struct Texts(Vec<(String, Pos2)>);

impl std::fmt::Debug for Texts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (text, at) in &self.0 {
            write!(f, "\n{:6.0} {text:?}", at.y)?;
        }
        Ok(())
    }
}

impl Texts {
    pub(super) fn count(&self, part: &str) -> usize {
        self.0
            .iter()
            .filter(|(text, _)| text.contains(part))
            .count()
    }
    /// The page says this once, in the row of a failed turn and next to Retry. Returns where.
    pub(crate) fn assert_in_its_row(&self, label: &str, why: &str) -> f32 {
        assert_eq!(self.count(why), 1, "{why:?} is not there once: {self:?}");
        let (_, at) = self.0.iter().find(|(text, _)| text == why).unwrap();
        for name in [label, "Retry"] {
            let above = |(t, p): &(String, Pos2)| t == name && (20.0..60.).contains(&(at.y - p.y));
            assert!(self.0.iter().any(above), "no {name}: {self:?}");
        }
        at.y
    }
}

/// What is in view, frame by frame until the window has nothing more to redraw.
pub(super) fn frames(h: &mut Harness, mut events: Vec<Event>) -> Vec<Texts> {
    let mut frames = vec![];
    loop {
        assert!(frames.len() < 200, "the window never comes to rest");
        let input = RawInput {
            events: std::mem::take(&mut events),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
            ..Default::default()
        };
        let mut output = h.ctx.run_ui(input, |ui| {
            h.live
                .show(ui, &h.state, &mut |command| h.commands.push(command))
        });
        output.textures_delta.clear();
        let mut texts: Vec<_> = output
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                Shape::Text(t) => {
                    let r = Rect::from_min_size(t.pos, t.galley.size());
                    // The letters have some room above and below them.
                    let all = r.shrink2(vec2(r.width() / 2., 2.));
                    s.clip_rect
                        .contains_rect(all)
                        .then(|| (t.galley.text().to_owned(), r.center()))
                }
                _ => None,
            })
            .collect();
        texts.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));
        frames.push(Texts(texts));
        let mut views = output.viewport_output.values();
        if views.all(|v| !v.repaint_delay.is_zero()) {
            return frames;
        }
    }
}

fn open(h: &mut Harness, screen: Screen) -> Texts {
    h.live.go(screen);
    frames(h, vec![]).pop().unwrap()
}

/// Turns the wheel over the page. More than zero goes back up.
fn scroll(h: &mut Harness, points: f32) -> Vec<Texts> {
    let events = vec![
        Event::PointerMoved(pos2(h.size.x - 300., 300.)),
        Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0., points),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        },
    ];
    frames(h, events)
}

/// The chat of a workstream in a window of this size.
pub(crate) fn chat(s: &State, stream: domain::Id, size: Vec2) -> Texts {
    let mut h = Harness::new(s.clone());
    h.size = size;
    open(&mut h, Chat(stream))
}

/// Another state for an open window, with new IDs.
fn later(h: &Harness) -> State {
    State {
        next: h.state.next,
        ..state()
    }
}

fn next(s: &mut State) -> domain::Id {
    s.next += 1;
    s.next
}

fn start(s: &mut State, stream: domain::Id, role: &str) -> domain::Id {
    let id = next(s);
    s.tasks.push(Task {
        id,
        stream,
        role: role.into(),
        prompt: "Is it ready?".into(),
        status: "Running".into(),
        ..Default::default()
    });
    id
}

fn say(s: &mut State, stream: domain::Id, author: &str, text: &str) {
    let id = next(s);
    s.messages.push(Message {
        id,
        stream,
        author: author.into(),
        text: text.into(),
        ..Default::default()
    });
}

fn draft(s: &mut State, stream: domain::Id) {
    let id = next(s);
    s.proposals.push(Proposal {
        id,
        stream,
        revision: 1,
        change: Change::Action("change.comment".into()),
        target: "shop/api !12".into(),
        body: "The retry loop never backs off, so a slow database gets more load.".into(),
        ..Default::default()
    });
    say(s, stream, "Proposal", "");
    s.messages.last_mut().unwrap().proposal = Some(id);
}

/// The end of a turn as earlier builds saved it.
fn fail(s: &mut State, turn: domain::Id) {
    let t = s.tasks.iter_mut().find(|t| t.id == turn).unwrap();
    t.status = "Failed".into();
    t.result = WHY.into();
    let (stream, text) = (t.stream, t.failure());
    say(s, stream, "System", &text);
    s.notice = text;
}

#[test]
fn a_failed_turn_is_told_in_one_place() {
    let mut s = state();
    for (role, stream) in [("Lead", 5), ("Sort", 0)] {
        let turn = start(&mut s, stream, role);
        fail(&mut s, turn);
    }
    // The row of the turn says it, next to Retry.
    let mut h = Harness::new(s);
    let told = |h: &mut Harness, screen| -> Vec<String> {
        let texts = open(h, screen).0.into_iter().map(|(text, _)| text);
        texts.filter(|text| text.contains(WHY)).collect()
    };
    for screen in [Chat(0), Agents(0)] {
        assert_eq!(told(&mut h, screen), [WHY], "{screen:?}");
    }
    // Everywhere else the banner does, and names what failed.
    let banner = format!("Sort failed · {WHY}");
    for screen in [Home, Events(None), Queue, Agents(5)] {
        let texts = told(&mut h, screen);
        assert_eq!(
            texts.iter().filter(|t| **t == banner).count(),
            1,
            "{texts:?}"
        );
    }
    h.label("Dismiss");
    assert!(matches!(h.commands.last(), Some(Command::ClearNotice)));
    h.state.notice.clear();
    assert_eq!(told(&mut h, Chat(5)), [WHY]);
    // Without the row, the message is what is left.
    h.state.tasks.clear();
    assert_eq!(told(&mut h, Chat(5)), [BANNER]);
}

/// Its review says how the search went.
#[test]
fn the_turns_of_a_review_have_no_row_in_the_chat_of_the_sorting_hat() {
    let mut s = state();
    for (status, review) in [("Failed", Some(4)), ("Running", Some(4)), ("Running", None)] {
        let turn = start(&mut s, 0, "Hat");
        let t = s.tasks.iter_mut().find(|t| t.id == turn).unwrap();
        (t.status, t.review) = (status.into(), review);
        if review.is_some() {
            (t.role, t.result) = ("Discover".into(), WHY.into());
        }
    }
    let mut h = Harness::new(s);
    // The chat shows the working Hat as dots above the composer, not as a row.
    for (screen, rows) in [(Chat(0), 0), (Agents(0), 1)] {
        let texts = open(&mut h, screen);
        assert_eq!(texts.count("Discover"), 0, "{texts:?}");
        assert_eq!(texts.count(WHY), 0, "{texts:?}");
        assert_eq!(texts.count("Running"), rows, "{texts:?}");
    }
}

/// The working agent of a chat is the dots just above the composer, with Stop beside them.
#[test]
fn a_working_lead_is_dots_above_the_composer_not_a_row() {
    // From its first tool call on, the status of a turn is what it does.
    let doing = ["Running", "Using Read", "Waiting for permission"];
    for (size, status) in SIZES.into_iter().flat_map(|s| doing.map(|d| (s, d))) {
        let mut s = state();
        say(&mut s, 5, "You", "Is it ready?");
        let turn = start(&mut s, 5, "Lead");
        s.tasks.last_mut().unwrap().status = status.into();
        let mut h = Harness::new(s);
        h.size = size;
        let texts = open(&mut h, Chat(5));
        assert_eq!(texts.count(status), 0, "{texts:?}");
        let at = |name: &str| texts.0.iter().find(|(t, _)| t == name).map(|(_, p)| *p);
        let stop = at("Stop").unwrap_or_else(|| panic!("no Stop: {texts:?}"));
        let input = at("Message Lead…").unwrap_or_else(|| panic!("no input: {texts:?}"));
        assert!((10.0..60.).contains(&(input.y - stop.y)), "{texts:?}");
        h.label("Stop");
        assert!(matches!(h.commands.last(), Some(Command::Stop(id)) if *id == turn));
        // Once the turn ends, the strip goes away.
        h.state.tasks.clear();
        let texts = open(&mut h, Chat(5));
        assert_eq!(texts.count("Stop"), 0, "{texts:?}");
    }
}

#[test]
fn another_error_still_shows_beside_a_failed_turn() {
    let mut s = state();
    let turn = start(&mut s, 5, "Lead");
    fail(&mut s, turn);
    s.notice = "Disk full".into();
    let texts = chat(&s, 5, SIZES[1]);
    assert_eq!(texts.count("Disk full"), 1, "{texts:?}");
}

#[test]
fn a_turn_that_posted_drafts_says_below_them_why_it_failed() {
    for size in SIZES {
        for drafts in (0..5).rev() {
            let mut s = state();
            let turn = start(&mut s, 5, "Lead");
            for _ in 0..drafts {
                draft(&mut s, 5);
            }
            fail(&mut s, turn);
            let texts = chat(&s, 5, size);
            let y = texts.assert_in_its_row("Failed", WHY);
            if drafts == 0 {
                assert!(!texts.0.iter().any(|(t, _)| t == "Approve"), "{texts:?}");
            } else if drafts == 1 {
                let (_, at) = texts
                    .0
                    .iter()
                    .find(|(t, _)| t == "Approve")
                    .unwrap_or_else(|| panic!("missing Approve: {texts:?}"));
                assert!(at.y > y, "{texts:?}");
            } else {
                let heading = format!("{drafts} approvals waiting");
                let (_, at) = texts
                    .0
                    .iter()
                    .find(|(t, _)| t == &heading)
                    .unwrap_or_else(|| panic!("missing {heading}: {texts:?}"));
                assert!(at.y > y, "{texts:?}");
            }
        }
    }
}

#[test]
fn a_failure_elsewhere_is_told_although_a_row_here_says_the_same() {
    for [first, second] in [[5, 6], [6, 5]] {
        let mut s = state();
        s.streams.push(Workspace {
            id: 6,
            name: "Payments".into(),
            ..Default::default()
        });
        let a = (first, start(&mut s, first, "Lead"));
        let b = (second, start(&mut s, second, "Lead"));
        // Whichever started first, the turn there is the last one that failed.
        for stream in [5, 6] {
            fail(&mut s, if a.0 == stream { a.1 } else { b.1 });
        }
        for size in SIZES {
            let texts = chat(&s, 5, size);
            assert_eq!(texts.count(BANNER), 1, "{texts:?}");
            chat(&s, 6, size).assert_in_its_row("Failed", WHY);
        }
    }
}

#[test]
fn the_banner_tells_a_failure_whose_row_is_out_of_view() {
    let mut h = Harness::new(state());
    for size in SIZES {
        h.size = size;
        // Agents lists the subagents that a turn started above it.
        for children in [0, 1, 4, 8, 10, 12, 16, 24] {
            let mut s = later(&h);
            let turn = start(&mut s, 5, "Lead");
            for _ in 0..children {
                start(&mut s, 5, "Subagent");
            }
            fail(&mut s, turn);
            h.state = s;
            let texts = open(&mut h, Agents(5));
            assert_eq!(texts.count(WHY), 1, "{children} at {size}: {texts:?}");
        }
        // Events that wait and log lines that were routed since stand below a failed sort.
        for (waiting, since) in [(0, 0), (1, 0), (5, 0), (40, 1), (3, 3), (40, 12)] {
            let mut s = later(&h);
            for _ in 0..waiting {
                let id = next(&mut s);
                s.events.push(domain::Event {
                    id,
                    pending: true,
                    ..Default::default()
                });
            }
            let turn = start(&mut s, 0, "Sort");
            fail(&mut s, turn);
            for _ in 0..since {
                let id = next(&mut s);
                s.batches.push(domain::Batch {
                    id,
                    cached: true,
                    ..Default::default()
                });
            }
            h.state = s;
            let texts = open(&mut h, Chat(0));
            assert_eq!(
                texts.count(WHY),
                1,
                "{waiting} {since} at {size}: {texts:?}"
            );
        }
    }
}

#[test]
fn an_open_page_gets_a_banner_when_newer_things_push_the_failed_row_away() {
    // They come in below it in a chat and above it among agents.
    for (screen, older) in [(Chat(5), 900.), (Agents(5), -900.)] {
        let add = |s: &mut State| match screen {
            Chat(_) => say(
                s,
                5,
                "Lead",
                "The retry loop never backs off, so a slow database gets more load.",
            ),
            _ => _ = start(s, 5, "Subagent"),
        };
        let mut s = state();
        for _ in 0..24 {
            add(&mut s);
        }
        let turn = start(&mut s, 5, "Lead");
        let mut h = Harness::new(s);
        open(&mut h, screen);
        fail(&mut h.state, turn);
        let shown = frames(&mut h, vec![]);
        assert!(shown.iter().all(|t| t.count(BANNER) == 0), "{shown:?}");
        shown.last().unwrap().assert_in_its_row("Failed", WHY);
        // Looking at what was there before is no reason for one.
        let shown = scroll(&mut h, older);
        assert!(shown.iter().all(|t| t.count(BANNER) == 0), "{shown:?}");
        assert_eq!(shown.last().unwrap().count(WHY), 0, "{shown:?}");
        let shown = scroll(&mut h, -older);
        assert!(shown.iter().all(|t| t.count(BANNER) == 0), "{shown:?}");
        shown.last().unwrap().assert_in_its_row("Failed", WHY);
        // What other agents do since then is one, as soon as the row is gone.
        let mut banners = vec![];
        for _ in 0..14 {
            add(&mut h.state);
            let shown = frames(&mut h, vec![]).pop().unwrap();
            assert_eq!(shown.count(WHY), 1, "{shown:?}");
            banners.push(shown.count(BANNER));
        }
        assert!(banners.is_sorted() && banners[0] == 0 && banners[13] == 1);
    }
}

#[test]
fn someone_reading_further_up_learns_of_a_failure() {
    let mut s = state();
    let turn = start(&mut s, 5, "Lead");
    for _ in 0..12 {
        say(
            &mut s,
            5,
            "Lead",
            "The retry loop never backs off, so a slow database gets more load.",
        );
    }
    let mut h = Harness::new(s);
    open(&mut h, Chat(5));
    scroll(&mut h, 900.);
    fail(&mut h.state, turn);
    let shown = frames(&mut h, vec![]).pop().unwrap();
    assert_eq!((shown.count(BANNER), shown.count(WHY)), (1, 1), "{shown:?}");
    let shown = scroll(&mut h, -2000.).pop().unwrap();
    shown.assert_in_its_row("Failed", WHY);
}

#[test]
fn a_banner_too_long_for_its_place_scrolls_to_its_end_and_back() {
    let mut h = Harness::new(state());
    let lines: Vec<_> = (1..=20).map(|n| format!("Problem {n}")).collect();
    h.state.notice = lines.join("\n");
    let text = h.state.notice.clone();
    let start = composer::field(&mut h, &text);
    assert!(start.text.top() >= start.clip.top() - 1.);
    assert!(start.text.bottom() > start.clip.bottom() + 100.);

    // Also beside its short lines.
    for x in [start.clip.left() + 5., start.clip.right() - 5.] {
        let at = pos2(x, start.clip.center().y);
        h.wheel(at, -5000.);
        let end = composer::field(&mut h, &text);
        assert!((end.text.bottom() - end.clip.bottom()).abs() < 3.);
        h.wheel(at, 5000.);
        assert_eq!(composer::field(&mut h, &text).text, start.text);
    }
}
