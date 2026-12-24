//! Writing a message: all of it shows, on as many lines as it takes.
use super::*;

/// Where the text of the message is, and what part of the window shows it.
pub(super) struct Field {
    pub(super) text: Rect,
    pub(super) clip: Rect,
    rows: usize,
}

impl Field {
    pub(super) fn assert_all_shows(&self) {
        let (text, clip) = (self.text, self.clip);
        assert!(clip.expand(1.).contains_rect(text), "{text} in {clip}");
    }
}

/// What the window shows of the message that is being written, after the page has made room for it.
/// It finds any other text too.
pub(super) fn field(h: &mut Harness, text: &str) -> Field {
    for _ in 0..2 {
        h.frame(vec![]);
    }
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..Default::default()
    };
    let mut output = h
        .ctx
        .run_ui(input, |ui| h.live.show(ui, &h.state, &mut |_| {}));
    output.textures_delta.clear();
    let mut found = output.shapes.into_iter().filter_map(|s| match s.shape {
        Shape::Text(t) if t.galley.text() == text => Some(Field {
            text: Rect::from_min_size(t.pos, t.galley.size()),
            clip: s.clip_rect,
            rows: t.galley.rows.len(),
        }),
        _ => None,
    });
    found.next().unwrap_or_else(|| panic!("missing {text}"))
}

fn chat(size: Vec2) -> Harness {
    let mut h = Harness::new(state());
    h.size = size;
    h.live.go(Chat(5));
    h.frame(vec![]);
    h.label("Message Lead…");
    h
}

fn write(h: &mut Harness, text: &str) {
    h.frame(vec![Event::Text(text.into())]);
}

#[test]
fn a_long_message_wraps_and_the_composer_grows_with_it() {
    for size in failures::SIZES {
        let mut h = chat(size);
        write(&mut h, "Short");
        let short = field(&mut h, "Short");
        short.assert_all_shows();
        assert_eq!(short.rows, 1);

        let more = " and then the build of the release branch failed again".repeat(6);
        write(&mut h, &more);
        let long = field(&mut h, &format!("Short{more}"));
        long.assert_all_shows();
        assert!(long.rows > 2, "{} rows", long.rows);
        // It grows upwards: the buttons below it stay where they are.
        assert!(long.text.top() < short.text.top() - 20.);
        assert!((long.text.bottom() - short.text.bottom()).abs() < 1.);
    }
}

#[test]
fn shift_enter_starts_a_line_and_enter_sends_them_all() {
    let mut h = chat(vec2(1220., 850.));
    write(&mut h, "First");
    h.modifiers = Modifiers::SHIFT;
    let enter = Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::SHIFT,
    };
    h.frame(vec![enter]);
    h.modifiers = Modifiers::NONE;
    write(&mut h, "Second");
    let both = field(&mut h, "First\nSecond");
    both.assert_all_shows();
    assert_eq!(both.rows, 2);
    assert!(!h.commands.iter().any(|c| matches!(c, Command::Send { .. })));

    h.frame(vec![key(Key::Enter)]);
    assert!(
        matches!(h.commands.last(), Some(Command::Send { stream: 5, text, .. }) if text == "First\nSecond")
    );
    // It stays as it was until it is saved.
    let saving = field(&mut h, "First\nSecond");
    saving.assert_all_shows();
    assert!((saving.text.top() - both.text.top()).abs() < 1.);
}

#[test]
fn a_message_too_long_for_the_window_scrolls_from_its_beginning_to_the_cursor() {
    for size in failures::SIZES {
        let mut h = chat(size);
        let text = (1..=60).map(|n| format!("Line {n}")).collect::<Vec<_>>();
        let text = text.join("\n");
        h.frame(vec![Event::Paste(text.clone())]);
        let end = field(&mut h, &text);
        assert!(end.clip.height() < size.y / 2., "{}", end.clip);
        assert!(
            (end.text.bottom() - end.clip.bottom()).abs() < 3.,
            "{} in {}",
            end.text,
            end.clip
        );

        h.frame(vec![Event::PointerMoved(end.clip.center())]);
        h.frame(vec![Event::MouseWheel {
            source: MouseWheelSource::Wheel,
            unit: MouseWheelUnit::Point,
            delta: vec2(0., 5000.),
            phase: TouchPhase::Move,
            modifiers: Modifiers::NONE,
        }]);
        for _ in 0..60 {
            h.frame(vec![]);
        }
        let start = field(&mut h, &text);
        assert!(
            (start.text.top() - start.clip.top()).abs() < 3.,
            "{} in {}",
            start.text,
            start.clip
        );
    }
}

#[test]
fn a_long_message_about_the_drafts_wraps_too() {
    let mut h = shape::open(shape::reviewed());
    let hint = "Tell me what you’d like to change…";
    h.label(hint);
    let long = "Combine the payment retries with the OAuth migration ".repeat(5);
    write(&mut h, &long);
    let shown = field(&mut h, &long);
    shown.assert_all_shows();
    assert!(shown.rows > 1);
    h.frame(vec![key(Key::Enter)]);
    assert_eq!(discover::told(&h), [format!("Ask 20 {}", long.trim())]);
}
