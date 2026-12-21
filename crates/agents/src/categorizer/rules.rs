//! Mechanical pre-categorizer skip rules: only the three mechanical skips settle before
//! the Categorizer model; everything else — including the person's own messages — goes to the
//! Categorizer.
//!
//! In order, the first that applies wins:
//! 1. `history`: it occurred before its scope was first declared (or, with no scope, before
//!    its bridge was added);
//! 2. `deleted`: a tombstone (`SPEC §10.3`);
//! 3. `sent_by_armageddon`: the echo of an action Armageddon itself sent (prevents loops);
//! 4. everything else goes to the Categorizer (`Ruled::Ask`).

use serde::{Deserialize, Serialize};

use super::{CategorizerEvent, Skip};

/// What the mechanical skip rules make of one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ruled {
    /// Settled mechanically: never sent to the Categorizer model.
    Skip(Skip),
    /// Sent to the Categorizer model.
    Ask,
}

pub fn rule(ev: &CategorizerEvent) -> Ruled {
    if ev.history && ev.unlinked_from.is_empty() {
        return Ruled::Skip(Skip::History);
    }
    if ev.event.deleted {
        return Ruled::Skip(Skip::Tombstone);
    }
    if ev.sent_by_armageddon {
        return Ruled::Skip(Skip::ArmageddonSent);
    }
    Ruled::Ask
}
