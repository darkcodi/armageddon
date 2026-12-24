//! A sidebar with more workstreams than fit in the window.
use super::*;

/// Workstreams 100 to 139, "Work 0" to "Work 39", of which 0 is open.
fn many() -> Harness {
    let mut s = state();
    s.streams = (0..40)
        .map(|n| Workspace {
            id: 100 + n,
            name: format!("Work {n}"),
            ..Default::default()
        })
        .collect::<Vec<_>>()
        .into();
    s.next = 140;
    let h = Harness::new(s);
    assert_eq!(h.live.screen, Chat(100));
    h
}

fn wheel(h: &mut Harness, at: Pos2, by: f32) {
    let wheel = Event::MouseWheel {
        unit: MouseWheelUnit::Point,
        delta: vec2(0., by),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    };
    h.frame(vec![Event::PointerMoved(at), wheel]);
    for _ in 0..30 {
        h.frame(vec![]);
    }
}

/// Where the row of a workstream is, also when it is scrolled out of view.
fn row(h: &mut Harness, name: &str) -> Pos2 {
    let side = h.live.side_width(h.size.x);
    let labels = h.frame(vec![]);
    let mut rows = labels.iter().filter(|(s, p)| s == name && p.x < side);
    rows.find(|(_, p)| p.y > 68.).expect(name).1
}

/// Between the heading of the list and the settings below it.
fn in_view(h: &Harness, at: Pos2) -> bool {
    (252. ..h.size.y - 64.).contains(&at.y)
}

#[test]
fn the_wheel_scrolls_the_workstreams_to_the_last_and_back() {
    // Anywhere over the rows, from one edge to the other.
    for x in [6., SIDE / 2., SIDE - 6.] {
        let mut h = many();
        let first = row(&mut h, "Work 0");
        let last = row(&mut h, "Work 39");
        assert!(in_view(&h, first) && !in_view(&h, last), "{first} {last}");

        wheel(&mut h, pos2(x, 500.), -5000.);
        let last = row(&mut h, "Work 39");
        assert!(in_view(&h, last), "at {x}: {last}");
        h.click(last);
        assert_eq!(h.live.screen, Chat(139));

        wheel(&mut h, pos2(x, 500.), 5000.);
        assert_eq!(row(&mut h, "Work 0").y, first.y);
    }
}

#[test]
fn a_sidebar_with_only_icons_scrolls_too() {
    let mut h = many();
    h.live.small = true;
    // Its lowest icon is another workstream after scrolling to the end.
    let lowest = pos2(SIDE_SMALL / 2., h.size.y - 64. - 21.);
    wheel(&mut h, lowest, -5000.);
    h.click(lowest);
    assert_eq!(h.live.screen, Chat(139));
}

#[test]
fn a_short_list_of_workstreams_stays_in_place() {
    let mut h = Harness::new(state());
    let at = row(&mut h, "Investigate");
    wheel(&mut h, at, -5000.);
    assert_eq!(row(&mut h, "Investigate"), at);
}
