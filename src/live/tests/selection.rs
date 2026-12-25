//! People can select and copy what is said in a chat, theirs and the agents'.
use super::*;

impl Harness {
    /// Runs a frame and returns each text with where it is, and what was copied.
    fn placed(&mut self, events: Vec<Event>) -> (Vec<(String, Rect)>, Vec<String>) {
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            ..Default::default()
        };
        let mut output = self.ctx.run_ui(input, |ui| {
            self.live.show(ui, &self.state, &mut |_| {});
        });
        output.textures_delta.clear();
        let copied = output
            .platform_output
            .commands
            .into_iter()
            .filter_map(|c| match c {
                OutputCommand::CopyText(text) => Some(text),
                _ => None,
            })
            .collect();
        let texts = output
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                Shape::Text(t) => Some((
                    t.galley.text().to_owned(),
                    Rect::from_min_size(t.pos, t.galley.size()),
                )),
                _ => None,
            })
            .collect();
        (texts, copied)
    }

    /// Drags across all of `text` and copies what is selected.
    fn copy_across(&mut self, text: &str) -> String {
        let (texts, _) = self.placed(vec![]);
        let (_, r) = texts
            .iter()
            .find(|(s, _)| s == text)
            .unwrap_or_else(|| panic!("missing {text} in {texts:?}"));
        let (from, to) = (
            r.left_center() + vec2(1., 0.),
            r.right_center() - vec2(1., 0.),
        );
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.placed(vec![Event::PointerMoved(from), button(from, true)]);
        for step in 1..=4 {
            let at = from.lerp(to, step as f32 / 4.);
            self.placed(vec![Event::PointerMoved(at)]);
        }
        self.placed(vec![button(to, false)]);
        let (_, copied) = self.placed(vec![Event::Copy]);
        copied.concat()
    }
}

#[test]
fn chat_text_from_the_person_and_the_agent_can_be_selected_and_copied() {
    let mut s = state();
    for (id, author, text) in [
        (8, "You", "Why did checkout time out?"),
        (9, "Lead", "The retry loop waited too long."),
        (10, "System", "Deploy finished."),
    ] {
        s.messages.push(Message {
            id,
            stream: 5,
            author: author.into(),
            text: text.into(),
            ..Default::default()
        });
    }
    let mut h = Harness::new(s);
    h.live.go(Chat(5));
    h.frame(vec![]);
    for text in [
        "Why did checkout time out?",
        "The retry loop waited too long.",
        "Deploy finished.",
    ] {
        assert_eq!(h.copy_across(text), text);
    }
}
