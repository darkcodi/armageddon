//! Links in a chat open in the browser, and show where they lead.
use super::*;
use std::sync::Arc;

const MR: &str = "https://gitlab.example.com/pay/api/-/merge_requests/118";

fn chat(author: &str, text: &str) -> Harness {
    let mut s = state();
    s.messages.push(Message {
        id: 8,
        stream: 5,
        author: author.into(),
        text: text.into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Chat(5));
    h.frame(vec![]);
    h
}

impl Harness {
    fn drawn(&mut self, events: Vec<Event>) -> (Vec<(Arc<Galley>, Pos2)>, PlatformOutput) {
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            ..Default::default()
        };
        let mut output = self
            .ctx
            .run_ui(input, |ui| self.live.show(ui, &self.state, &mut |_| {}));
        output.textures_delta.clear();
        let texts = output.shapes.into_iter().filter_map(|s| match s.shape {
            Shape::Text(t) => Some((t.galley.clone(), t.pos)),
            _ => None,
        });
        (texts.collect(), output.platform_output)
    }

    /// The middle of the character at `at` of the first `part` that shows.
    fn place(&mut self, part: &str, at: usize) -> Pos2 {
        let (texts, _) = self.drawn(vec![]);
        let found = texts.iter().find_map(|(g, pos)| {
            let (before, _) = g.text().split_once(part)?;
            let i = before.chars().count() + at;
            let [a, b] = [i, i + 1].map(|i| g.pos_from_cursor(text::CCursor::new(i)));
            let x = if a.min.y == b.min.y {
                b.min.x
            } else {
                a.min.x + 4.
            };
            Some(*pos + vec2((a.min.x + x) / 2., a.center().y))
        });
        found.unwrap_or_else(|| panic!("missing {part}"))
    }

    fn opens(&mut self, part: &str, at: usize) -> Vec<String> {
        let pos = self.place(part, at);
        self.click(pos);
        std::mem::take(&mut self.opened_urls)
    }

    fn cursor(&mut self, part: &str) -> CursorIcon {
        let pos = self.place(part, 1);
        self.drawn(vec![Event::PointerMoved(pos)]);
        self.drawn(vec![]).1.cursor_icon
    }

    fn shows(&mut self, text: &str) -> bool {
        self.drawn(vec![])
            .0
            .iter()
            .any(|(g, _)| g.text().contains(text))
    }
}

#[test]
fn a_link_in_a_chat_shows_its_label_and_opens() {
    let mut h = chat("Lead", &format!("Fixed in [MR `!118`]({MR}), please look."));
    assert!(h.shows("Fixed in MR !118, please look."));
    assert_eq!(h.opens("MR !118", 0), [MR]);
    assert_eq!(h.opens("MR !118", 5), [MR]);
    assert_eq!(h.cursor("MR !118"), CursorIcon::PointingHand);
    for text in ["Fixed", "please"] {
        assert!(h.opens(text, 1).is_empty());
        assert_eq!(h.cursor(text), CursorIcon::Text);
    }
}

#[test]
fn an_address_opens_whoever_wrote_it() {
    for author in ["Lead", "Hat", "You", "Bridge"] {
        let mut h = chat(author, &format!("See {MR}."));
        assert_eq!(h.opens(MR, 12), [MR], "{author}");
        assert!(h.opens("See", 1).is_empty(), "{author}");
    }
}

#[test]
fn a_link_opens_on_each_row_it_goes_over() {
    let long = format!("{MR}?{}", "note=retry&".repeat(40));
    let mut h = chat("Lead", &format!("See {long}end"));
    let (first, last) = (h.place(MR, 2), h.place("&end", 1));
    assert!(last.y > first.y + 20., "{first} {last}");
    assert_eq!(h.opens(MR, 2), [format!("{long}end")]);
    assert_eq!(h.opens("&end", 1), [format!("{long}end")]);
}

#[test]
fn links_open_in_lists_quotes_headings_and_tables() {
    for text in [
        format!("- [the fix]({MR})"),
        format!("> [the fix]({MR})"),
        format!("## [the fix]({MR})"),
        format!("| MR | State |\n| --- | --- |\n| [the fix]({MR}) | open |"),
    ] {
        assert_eq!(chat("Lead", &text).opens("the fix", 2), [MR], "{text}");
    }
}

#[test]
fn a_drag_across_a_link_selects_text_and_opens_nothing() {
    let mut h = chat("Lead", &format!("Look at [the fix]({MR}) now"));
    let (from, to) = (h.place("the fix", 1), h.place("now", 2));
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    h.frame(vec![Event::PointerMoved(from), button(from, true)]);
    for step in 1..=4 {
        h.frame(vec![Event::PointerMoved(from.lerp(to, step as f32 / 4.))]);
    }
    h.frame(vec![button(to, false)]);
    let (_, output) = h.drawn(vec![Event::Copy]);
    let copied = output.commands.iter().find_map(|c| match c {
        OutputCommand::CopyText(text) => Some(text.as_str()),
        _ => None,
    });
    assert!(copied.is_some_and(|s| s.contains("fix no")), "{copied:?}");
    assert!(h.opened_urls.is_empty());
}

#[test]
fn only_web_links_look_and_act_like_one() {
    for to in ["src/retry.rs", "file:///etc/passwd", "javascript:alert(1)"] {
        let mut h = chat("Lead", &format!("See [the file]({to})."));
        assert!(h.opens("the file", 2).is_empty(), "{to}");
        assert_eq!(h.cursor("the file"), CursorIcon::Text, "{to}");
    }
}

#[test]
fn a_link_shows_where_it_leads() {
    // On hover, and in the text if its label names another site.
    let mut h = chat("Lead", &format!("[the fix]({MR})"));
    assert!(!h.shows(MR));
    let pos = h.place("the fix", 2);
    h.frame(vec![Event::PointerMoved(pos)]);
    let shown = (0..90).any(|_| h.shows(MR));
    assert!(shown);
    let mut h = chat("Lead", &format!("[https://bank.example.com]({MR})"));
    assert!(h.shows(&format!("https://bank.example.com ({MR})")));
}
