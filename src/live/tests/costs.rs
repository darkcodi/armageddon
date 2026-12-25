//! What a workstream has cost, in the header.
use super::*;
use domain::{LeadSession, Task};

fn turn(id: Id, stream: Id, role: &str, session: Option<u128>, cost: f64) -> Task {
    Task {
        id,
        stream,
        role: role.into(),
        session: session.map(|n| LeadSession {
            id: uuid::Uuid::from_u128(n),
            through: 0,
        }),
        model: "claude-opus-5-6".into(),
        cost: Some(cost),
        status: "Completed".into(),
        ..Default::default()
    }
}
/// The amounts in the header.
fn shown(h: &mut Harness) -> Vec<String> {
    let labels = h.frame(vec![]).into_iter();
    let amounts = labels.filter(|(text, pos)| text.contains('$') && pos.y < 68.);
    amounts.map(|(text, _)| text).collect()
}

#[test]
fn the_header_shows_what_a_workstream_and_the_sorting_hat_cost() {
    let mut h = Harness::new(state());
    // Nothing to say before the first turn.
    for screen in [Chat(5), Chat(0)] {
        h.live.go(screen);
        assert!(shown(&mut h).is_empty());
    }

    h.state.tasks = vec![
        turn(10, 5, "Lead", Some(1), 0.5),
        turn(11, 5, "Subagent", Some(2), 0.25),
        turn(12, 5, "Lead", Some(1), 1.25),
        turn(13, 0, "Sort", None, 0.004),
    ]
    .into();
    // The smallest window has room for it as well.
    for size in [h.size, vec2(960., 650.)] {
        h.size = size;
        for (screen, amount) in [
            (Chat(5), "$1.50"),
            (Agents(5), "$1.50"),
            (Events(Some(5)), "$1.50"),
            (Workspace(5), "$1.50"),
            (Chat(0), "<$0.01"),
        ] {
            h.live.go(screen);
            assert_eq!(shown(&mut h), [amount], "{screen:?} at {size:?}");
        }
        for screen in [Home, Queue, Events(None), Models] {
            h.live.go(screen);
            assert!(shown(&mut h).is_empty(), "{screen:?} at {size:?}");
        }
    }

    // A turn is listed with its own cost, not with that of the session so far.
    h.live.go(Agents(5));
    h.live.tasks.insert(12);
    let labels = h.frame(vec![]);
    assert!(
        labels.iter().any(|(text, _)| text.contains("· $0.7500")),
        "{labels:?}"
    );
}

#[test]
fn a_long_name_ends_before_the_cost() {
    let mut s = state();
    s.streams[0].name = "Checkout timeouts after the last deploy ".repeat(4);
    s.tasks = vec![turn(10, 5, "Lead", Some(1), 1234.5)].into();
    let mut h = Harness::new(s);
    let sizes = [(1220., SIDE), (960., SIDE), (960., SIDE_MAX)];
    let groups = ["", "Payments and everything around them"];
    for (group, (width, side)) in groups.iter().flat_map(|g| sizes.map(|size| (g, size))) {
        h.state.streams[0].group = (*group).into();
        h.size = vec2(width, 650.);
        h.live.side = side;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
            ..Default::default()
        };
        let mut output = h
            .ctx
            .run_ui(input, |ui| h.live.show(ui, &h.state, &mut |_| {}));
        output.textures_delta.clear();
        let texts = output.shapes.iter().filter_map(|s| match &s.shape {
            Shape::Text(t) if t.pos.y < 60. && t.pos.x > h.live.side_width(width) => {
                Some((t.galley.text(), t.visual_bounding_rect()))
            }
            _ => None,
        });
        let mut texts: Vec<_> = texts.collect();
        texts.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
        assert!(texts[0].0.starts_with("Checkout"), "{texts:?}");
        // It gives way before the name has too little room.
        let cost = texts.iter().any(|(text, _)| text.starts_with('$'));
        assert!(cost || width < 1000., "{texts:?}");
        assert!(!cost || texts[0].1.width() > 50., "{texts:?}");
        for pair in texts.windows(2) {
            assert!(pair[0].1.right() < pair[1].1.left(), "{texts:?}");
        }
    }
}

/// What is written below the header, and where.
fn page(h: &mut Harness) -> Vec<(String, Rect)> {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..Default::default()
    };
    let mut output = h
        .ctx
        .run_ui(input, |ui| h.live.show(ui, &h.state, &mut |_| {}));
    output.textures_delta.clear();
    let left = h.live.side_width(h.size.x);
    let texts = output.shapes.iter().filter_map(|s| match &s.shape {
        Shape::Text(t) if t.pos.y > 68. && t.pos.x > left => {
            Some((t.galley.text().to_owned(), t.visual_bounding_rect()))
        }
        _ => None,
    });
    texts.collect()
}

/// The texts in the row of the turn with this label, from left to right.
fn row(h: &mut Harness, label: &str) -> Vec<(String, Rect)> {
    let mut texts = page(h);
    let summary = texts.iter().find(|(text, _)| text.contains(label));
    let y = summary.unwrap_or_else(|| panic!("no {label}: {texts:?}")).1;
    texts.retain(|(_, r)| (r.center().y - y.center().y).abs() < 8.);
    texts.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
    texts
}

/// A time in November 2024, here.
fn november(day: u32, hour: u32, minute: u32) -> domain::Time {
    use chrono::TimeZone;
    let at = chrono::Local.with_ymd_and_hms(2024, 11, day, hour, minute, 0);
    at.unwrap().timestamp()
}

#[test]
fn each_agent_is_listed_with_when_it_was_triggered_and_its_own_cost() {
    let first = november(26, 9, 5);
    let labelled = |label: &str, at, task| Task {
        label: label.into(),
        at,
        ..task
    };
    let mut s = state();
    s.tasks = vec![
        labelled("first", first, turn(10, 5, "Lead", Some(1), 0.5)),
        labelled(
            "second",
            november(27, 16, 40),
            turn(11, 5, "Lead", Some(1), 1.25),
        ),
        labelled(
            "tiny",
            november(28, 20, 45),
            turn(12, 5, "Subagent", Some(2), 0.004),
        ),
        Task {
            cost: None,
            status: "Running".into(),
            ..labelled(
                "busy",
                november(28, 20, 48),
                turn(13, 5, "Subagent", Some(3), 0.),
            )
        },
    ]
    .into();
    let mut h = Harness::new(s);
    h.live.go(Agents(5));
    h.frame(vec![]);
    for (number, label, at, cost) in [
        ("1", "first", "Nov 26, 2024, 09:05", Some("$0.50")),
        // Not that of the whole session, which is $1.25.
        ("2", "second", "Nov 27, 2024, 16:40", Some("$0.75")),
        ("3", "tiny", "Nov 28, 2024, 20:45", Some("<$0.01")),
        ("4", "busy", "Nov 28, 2024, 20:48", None),
    ] {
        let texts = row(&mut h, label);
        let texts: Vec<_> = texts.iter().map(|(text, _)| &**text).collect();
        let end: Vec<_> = [Some(at), cost].into_iter().flatten().collect();
        assert_eq!(texts[0], number, "{texts:?}");
        let shown = texts.iter().filter(|text| **text != "Stop").skip(3);
        assert_eq!(shown.copied().collect::<Vec<_>>(), end, "{texts:?}");
    }
    // The times stand in line, whatever was spent.
    let mut time = |label| {
        let texts = row(&mut h, label);
        let time = texts.iter().find(|(text, _)| text.starts_with("Nov "));
        time.unwrap().1.right()
    };
    assert!((time("first") - time("tiny")).abs() < 2.);

    // An open one doesn't repeat it, and a chat goes on without.
    h.live.tasks.insert(10);
    let texts = page(&mut h);
    let again = timestamp(first);
    assert!(texts.iter().all(|(text, _)| *text != again), "{texts:?}");
    h.live.go(Chat(5));
    h.frame(vec![]);
    let texts = page(&mut h);
    assert!(texts.iter().any(|(t, _)| t.contains("busy")), "{texts:?}");
    let times = |(text, _): &(String, Rect)| text.starts_with("Nov ");
    assert!(!texts.iter().any(times), "{texts:?}");
}

#[test]
fn a_long_task_ends_before_its_time_and_cost() {
    let long = "Compare the retry budget on main with the one in the release branch ".repeat(3);
    for status in ["Completed", "Failed", "Running"] {
        let mut s = state();
        let task = Task {
            status: status.into(),
            label: long.clone(),
            // Another year and wide digits take the most room.
            at: november(28, 20, 48),
            ..turn(10, 5, "Subagent", Some(1), 123.45)
        };
        s.tasks = vec![task].into();
        let mut h = Harness::new(s);
        for (width, side) in [(1220., SIDE), (960., SIDE), (960., SIDE_MAX)] {
            h.size = vec2(width, 650.);
            h.live.side = side;
            h.live.go(Agents(5));
            h.frame(vec![]);
            let texts = row(&mut h, "$123.45");
            assert_eq!(texts[0].0, "1", "{texts:?}");
            assert_eq!(texts[1].0, "Subagent", "{texts:?}");
            // Only the widest sidebar leaves too little room for it beside a button.
            let summary = texts.iter().any(|(text, _)| text.starts_with(status));
            assert!(summary || side == SIDE_MAX, "{texts:?}");
            for pair in texts.windows(2) {
                assert!(pair[0].1.right() < pair[1].1.left(), "{texts:?}");
            }
        }
    }
}

#[test]
fn agents_keep_their_numbers_when_more_come_in() {
    let named = |id, stream, label: &str| Task {
        label: label.into(),
        ..turn(id, stream, "Lead", None, 0.5)
    };
    let mut s = state();
    // Those of other workstreams and of searches don't count.
    s.tasks = vec![
        named(10, 0, "sorted"),
        named(11, 5, "oldest"),
        Task {
            review: Some(3),
            ..named(12, 5, "search")
        },
        named(13, 5, "next"),
    ]
    .into();
    let mut h = Harness::new(s);
    h.live.go(Agents(5));
    h.frame(vec![]);
    let number = |h: &mut Harness, label| row(h, label).swap_remove(0);
    assert_eq!(number(&mut h, "oldest").0, "1");
    assert_eq!(number(&mut h, "next").0, "2");

    for id in 14..22 {
        h.state.tasks.push(named(id, 5, &format!("later {id}")));
    }
    let (first, one) = number(&mut h, "oldest");
    let (last, ten) = number(&mut h, "later 21");
    assert_eq!((&*first, &*last), ("1", "10"));
    assert_eq!(number(&mut h, "next").0, "2");
    // They end in line, and are part of the row that a click opens.
    assert!((one.right() - ten.right()).abs() < 2., "{one} {ten}");
    h.click(ten.center());
    assert!(h.live.tasks.contains(&21));
}
