//! The window for tests elsewhere that have a coordinator of their own.
use super::*;

pub(crate) struct Window(Harness);

impl Window {
    /// Open at the page that looks for the person's work.
    pub(crate) fn discover(state: State) -> Self {
        let mut h = Harness::new(state);
        h.live.go(Discover);
        h.frame(vec![]);
        Self(h)
    }
    /// Draws this state, and returns all that there is to read.
    pub(crate) fn show(&mut self, state: State) -> Vec<String> {
        self.0.state = state;
        self.0.frame(vec![]);
        let texts = self.0.frame(vec![]).into_iter();
        texts.map(|(text, _)| text).collect()
    }
    /// Clicks on this text. A button comes after a title with the same words.
    pub(crate) fn press(&mut self, text: &str) {
        let texts = self.0.frame(vec![]);
        let found = texts.iter().rfind(|(t, _)| t == text);
        let at = found.unwrap_or_else(|| panic!("no {text} in {texts:?}")).1;
        self.0.click(at);
    }
    /// What it has asked the coordinator for since the last time.
    pub(crate) fn asked(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.0.commands)
    }
}
