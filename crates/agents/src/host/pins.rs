//! The person's presses on a session's pins, told to it as turns: a choice made, a button
//! pressed, an item ticked or words written. Each is told once, by the store's seq
//! ([`SessionRecord::pressed_through`]): the daemon deletes a press only after the session
//! took it, so a restart can tell one again, and the session takes it once.

use armageddon_proto::local_api::pins::{Block, Pin, PinPressed, Press};
use serde_json::json;

use super::session::with_data;
use super::{HostError, SessionRecord, Turn, TurnKind};
use crate::mcp::Data;
use crate::mcp::result::{DATA_NOTE, PERSON_NOTE};

/// A press kept for the session: its seq in the store, the pin as it is now (`None` once it
/// has left the page) and what was pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinTold {
    pub seq: i64,
    pub pin: Option<Pin>,
    pub pressed: PinPressed,
}

impl PinTold {
    /// Whether the session was given it already.
    pub(super) fn given(&self, rec: &SessionRecord) -> bool {
        rec.pressed_through.is_some_and(|g| self.seq <= g)
    }

    /// The turn that tells it: our words, then the press as data. A field's words are the
    /// person's.
    pub(super) fn turn(&self, rec: &SessionRecord) -> Result<Turn, HostError> {
        let words = words(self.pin.as_ref(), &self.pressed);
        let (data, note) = match &self.pressed.press {
            Press::Input { text } => (
                Data::from(
                    json!({"pin": self.pressed.key, "block": self.pressed.block, "words": text}),
                ),
                PERSON_NOTE,
            ),
            _ => (Data::from(json!(self.pressed)), DATA_NOTE),
        };
        with_data(rec, &words, note, &data)
            .map(|text| Turn::of(text, TurnKind::Pin))
            .map_err(|_| HostError::Invalid("the press couldn't be written for the agent"))
    }
}

/// What the person did, in our words, naming the pin by its title as it is now, or by its key
/// once it has gone. A label the pin no longer has is left out, never guessed.
pub fn words(pin: Option<&Pin>, pressed: &PinPressed) -> String {
    let title = pin.map_or(pressed.key.as_str(), |p| p.title.as_str());
    let on = format!("on your pin \"{title}\"");
    let block = pin.and_then(|p| p.blocks.iter().find(|b| b.id() == Some(&pressed.block)));
    match &pressed.press {
        Press::Choose { index } => {
            let chosen = match block {
                Some(Block::Choice(c)) => usize::try_from(*index)
                    .ok()
                    .and_then(|i| c.choices.get(i))
                    .map(|choice| (choice, &c.question)),
                _ => None,
            };
            match chosen {
                Some((choice, question)) => {
                    format!("The person chose \"{choice}\" for \"{question}\" {on}.")
                }
                None => format!("The person made a choice {on}."),
            }
        }
        Press::Button { id } => {
            let label = match block {
                Some(Block::Buttons(row)) => row.buttons.iter().find(|b| b.id == *id),
                _ => None,
            };
            match label {
                Some(b) => format!("The person pressed \"{}\" {on}.", b.label),
                None => format!("The person pressed a button {on}."),
            }
        }
        Press::Tick { item, done } => {
            let did = if *done { "ticked" } else { "unticked" };
            let text = match block {
                Some(Block::Checklist(list)) => list.items.iter().find(|i| i.id == *item),
                _ => None,
            };
            match text {
                Some(i) => format!("The person {did} \"{}\" {on}.", i.text),
                None => format!("The person {did} an item {on}."),
            }
        }
        Press::Input { .. } => format!("The person wrote {on}:"),
    }
}

#[cfg(test)]
mod tests;
