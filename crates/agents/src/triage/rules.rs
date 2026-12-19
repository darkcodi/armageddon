//! Triage's skip rules (Proposal §5 & §16): only the three mechanical skips settle before
//! Stage-1 triage; everything else — including the person's own human messages — goes to the
//! triage model.
//!
//! In order, the first that applies wins:
//! 1. `history`: it occurred before its scope was first declared (or, with no scope, before
//!    its bridge was added);
//! 2. `deleted`: a tombstone (`SPEC §10.3`);
//! 3. `sent_by_armageddon`: the echo of an action Armageddon itself sent (prevents loops);
//! 4. everything else goes to the triage model (`Ruled::Ask(None)`).

use serde::{Deserialize, Serialize};

use super::{Floor, Skip, TriageEvent, Verdict};

/// What the pre-triage rules make of one event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ruled {
    /// Not triage's: the daemon's own handling applies.
    Skip(Skip),
    /// Legacy: kept for deserializing older 30-day `triage_records`.
    Decided(Verdict),
    /// Sent to the triage model. Optional legacy floor kept for deserializing older records.
    Ask(Option<Floor>),
}

pub fn rule(te: &TriageEvent) -> Ruled {
    if te.history {
        return Ruled::Skip(Skip::History);
    }
    if te.event.deleted {
        return Ruled::Skip(Skip::Tombstone);
    }
    if te.sent_by_armageddon {
        return Ruled::Skip(Skip::ArmageddonSent);
    }
    Ruled::Ask(None)
}
