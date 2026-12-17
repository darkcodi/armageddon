//! The palette's non-FTS fields. A term can match in any one field.
//! Case conversion can expand a character (İ). Keep the source spelling.

use armageddon_proto::Actor;
use armageddon_proto::local_api::search::MAX_MATCHED;
use serde_json::Value;

pub(super) struct Terms(Vec<String>);

impl Terms {
    pub fn new(text: &str) -> Self {
        Self(text.split_whitespace().map(fold).collect())
    }

    pub fn start(&self) -> Matches<'_> {
        Matches {
            terms: &self.0,
            pieces: vec![None; self.0.len()],
        }
    }
}

fn fold(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

pub(super) struct Matches<'a> {
    terms: &'a [String],
    pieces: Vec<Option<String>>,
}

impl Matches<'_> {
    pub fn actor(&mut self, actor: &Actor) {
        self.text(&actor.name);
        if let Some(display) = &actor.display_name {
            self.text(display);
        }
    }

    pub fn gist(&mut self, value: &Value) {
        match value {
            Value::String(s) => self.text(s),
            Value::Array(items) => items.iter().for_each(|item| self.gist(item)),
            Value::Object(map) => map.values().for_each(|item| self.gist(item)),
            _ => {}
        }
    }

    pub fn text(&mut self, value: &str) {
        self.field(value, false);
    }

    pub fn reference(&mut self, value: &str) {
        self.field(value, true);
    }

    fn field(&mut self, source: &str, reference: bool) {
        let folded = fold(source);
        for (term, piece) in self.terms.iter().zip(&mut self.pieces) {
            if piece.is_some() {
                continue;
            }
            let start = if reference {
                let Some(prefix) = folded.strip_suffix(term) else {
                    continue;
                };
                if prefix.ends_with(char::is_alphanumeric)
                    && term.starts_with(char::is_alphanumeric)
                {
                    continue;
                }
                prefix.len()
            } else {
                let Some(start) = folded.find(term) else {
                    continue;
                };
                start
            };
            // Include a whole source character even at a partial expansion.
            let mut offset = 0;
            let mut original = String::new();
            for c in source.chars() {
                if offset >= start + term.len() {
                    break;
                }
                offset += c.to_lowercase().map(char::len_utf8).sum::<usize>();
                if offset > start {
                    original.push(c);
                }
            }
            *piece = Some(original);
        }
    }

    pub fn finish(self) -> Option<Vec<String>> {
        let mut matched = Vec::new();
        for piece in self.pieces {
            let piece = piece?;
            if matched.len() < MAX_MATCHED && !matched.contains(&piece) {
                matched.push(piece);
            }
        }
        Some(matched)
    }
}
