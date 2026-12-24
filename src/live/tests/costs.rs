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
