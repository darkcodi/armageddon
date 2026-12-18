//! What the Pins page knows: the `pins` topic's list as pushes change it, and what each pin's
//! view holds of its own (a table's sort, a choice being changed, a press in flight).

use std::collections::{HashMap, HashSet};

use armageddon_proto::local_api::PinId;
use armageddon_proto::local_api::pins::{Pin, PinList, PinsChange};

/// A pin's version and live-wake counter: bumped whenever a `Changed` push (or replacement
/// snapshot) confirms the pin is active (`!resting`), so a press race (`stopped`) at the same
/// version wakes cleanly when the owning session resumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub(crate) version: u32,
    pub(crate) wake: u64,
}

/// Applies a fresh `pins` snapshot over `prev`: prunes `wakes` to live pins, and when replacing
/// an earlier list, bumps `wake` for every non-resting pin so one that ended and resumed across
/// a disconnect or resubscribe wakes back up cleanly.
pub(crate) fn snapshot(prev: Option<&PinList>, wakes: &mut HashMap<PinId, u64>, next: &PinList) {
    let keep: HashSet<&PinId> = next.pins.iter().map(|p| &p.id).collect();
    wakes.retain(|id, _| keep.contains(id));
    if prev.is_some() {
        for pin in &next.pins {
            if !pin.resting {
                *wakes.entry(pin.id.clone()).or_default() += 1;
            }
        }
    }
}

/// One push, applied: a pin came or changed (whole), or was removed. A change older than the
/// pin known (a press's answer that crossed it) is left out; a snapshot replaces everything.
/// Any accepted change that leaves the pin active (`!pin.resting`) bumps its `wake` counter.
pub(crate) fn apply(list: &mut PinList, wakes: &mut HashMap<PinId, u64>, change: PinsChange) {
    match change {
        PinsChange::Changed { pin } => match list.pins.iter_mut().find(|p| p.id == pin.id) {
            Some(known) if pin.version < known.version => {}
            Some(known) => {
                if !pin.resting {
                    *wakes.entry(pin.id.clone()).or_default() += 1;
                }
                *known = *pin;
            }
            None => {
                if !pin.resting {
                    *wakes.entry(pin.id.clone()).or_default() += 1;
                }
                list.pins.push(*pin);
            }
        },
        PinsChange::Removed { id } => {
            list.pins.retain(|p| p.id != id);
            wakes.remove(&id);
        }
    }
}

/// A pin as a press answered it, kept when it is newer than the one known. True when kept.
pub(crate) fn newer(list: &mut PinList, pin: Pin) -> bool {
    match list.pins.iter_mut().find(|p| p.id == pin.id) {
        Some(known) if pin.version > known.version => {
            *known = pin;
            true
        }
        _ => false,
    }
}

/// What a pin's view keeps of its own, by block index.
#[derive(Default)]
pub(crate) struct Local {
    /// Each table's sort as you chose it: its column, and whether descending.
    pub(crate) sorts: HashMap<usize, (usize, bool)>,
    /// Choices made that you are changing: their choices show again.
    pub(crate) changing: HashSet<usize>,
    /// The block whose press waits for its answer.
    pub(crate) pressing: Option<usize>,
    /// What the last press's answer said, under its block.
    pub(crate) said: Option<Said>,
    /// The version and wake stamp its agent was found finished at: its controls rest until
    /// either advances.
    pub(crate) stopped: Option<Stamp>,
    /// Sections you folded or opened, against the open the owner sent.
    pub(crate) sections: HashMap<usize, bool>,
    /// A field whose words the owner took: it clears on the next draw.
    pub(crate) clear: Option<usize>,
}

/// Words under a block after its press failed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Said {
    /// The block's index; `None` for the pin as a whole (Unpin).
    pub(crate) block: Option<usize>,
    pub(crate) words: String,
    /// Shown only while the pin is at this version and wake stamp.
    pub(crate) at: Option<Stamp>,
}

impl Local {
    /// Whether the pin at `at` takes presses now.
    pub(crate) fn ready(&self, at: Stamp) -> bool {
        self.pressing.is_none() && self.stopped != Some(at)
    }

    /// The words under block `block` of the pin at `at`.
    pub(crate) fn said(&self, block: Option<usize>, at: Stamp) -> Option<&str> {
        self.said
            .as_ref()
            .filter(|s| s.block == block && s.at.is_none_or(|a| a == at))
            .map(|s| s.words.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn list() -> PinList {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/local_api/objects/pins.json");
        let pins = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        PinList { pins }
    }

    fn ids(list: &PinList) -> Vec<&str> {
        list.pins.iter().map(|p| p.id.as_str()).collect()
    }

    #[test]
    fn a_change_replaces_in_place_a_new_pin_comes_last_and_a_removal_goes() {
        let mut l = list();
        let mut wakes = HashMap::new();
        let before = ids(&l).iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut billing = l.pins[2].clone();
        billing.title = "Changed".into();
        apply(
            &mut l,
            &mut wakes,
            PinsChange::Changed {
                pin: Box::new(billing),
            },
        );
        assert_eq!(ids(&l), before);
        assert_eq!(l.pins[2].title, "Changed");
        let mut new: Pin = serde_json::from_value(json!(l.pins[2])).unwrap();
        new.id = "pin_01JFQ00000000000000000NEW1".parse().unwrap();
        apply(
            &mut l,
            &mut wakes,
            PinsChange::Changed { pin: Box::new(new) },
        );
        assert_eq!(ids(&l).last(), Some(&"pin_01JFQ00000000000000000NEW1"));
        let sprint = l.pins[1].id.clone();
        apply(
            &mut l,
            &mut wakes,
            PinsChange::Removed { id: sprint.clone() },
        );
        assert!(l.pins.iter().all(|p| p.id != sprint));
        assert!(!wakes.contains_key(&sprint));
        assert_eq!(l.pins.len(), 6);
    }

    #[test]
    fn a_change_older_than_the_pin_known_is_left_out() {
        let mut l = list();
        let mut wakes = HashMap::new();
        let mut answer = l.pins[2].clone();
        answer.version += 2;
        answer.title = "Answered".into();
        assert!(newer(&mut l, answer.clone()));
        // A push sent just before the answer, crossing it.
        let mut push = answer.clone();
        push.version -= 1;
        push.title = "Crossed".into();
        apply(
            &mut l,
            &mut wakes,
            PinsChange::Changed {
                pin: Box::new(push),
            },
        );
        assert_eq!(l.pins[2].title, "Answered");
        assert_eq!(wakes.get(&answer.id).copied().unwrap_or(0), 0);
        // At the same version or later, it applies.
        let mut later = answer.clone();
        later.title = "Later".into();
        apply(
            &mut l,
            &mut wakes,
            PinsChange::Changed {
                pin: Box::new(later),
            },
        );
        assert_eq!(l.pins[2].title, "Later");
        assert_eq!(wakes.get(&answer.id).copied().unwrap_or(0), 1);
    }

    #[test]
    fn an_answer_replaces_only_an_older_pin_and_adds_none() {
        let mut l = list();
        let mut wakes = HashMap::new();
        let mut answer = l.pins[2].clone();
        answer.title = "Answered".into();
        // At the version known, or older: kept as it is.
        assert!(!newer(&mut l, answer.clone()));
        answer.version -= 1;
        assert!(!newer(&mut l, answer.clone()));
        assert_ne!(l.pins[2].title, "Answered");
        answer.version += 2;
        assert!(newer(&mut l, answer.clone()));
        assert_eq!(l.pins[2].title, "Answered");
        // A pin gone meanwhile doesn't come back on an answer.
        let id = answer.id.clone();
        apply(&mut l, &mut wakes, PinsChange::Removed { id });
        answer.version += 1;
        assert!(!newer(&mut l, answer));
        assert_eq!(l.pins.len(), 5);
    }

    #[test]
    fn a_pin_rests_only_at_the_stamp_its_agent_was_found_finished() {
        let mut local = Local::default();
        let v3_0 = Stamp {
            version: 3,
            wake: 0,
        };
        let v3_1 = Stamp {
            version: 3,
            wake: 1,
        };
        let v4_0 = Stamp {
            version: 4,
            wake: 0,
        };
        assert!(local.ready(v3_0));
        local.stopped = Some(v3_0);
        local.said = Some(Said {
            block: Some(0),
            words: "gone".into(),
            at: Some(v3_0),
        });
        assert!(!local.ready(v3_0));
        assert_eq!(local.said(Some(0), v3_0), Some("gone"));
        // Same version with a live wake clears both stopped and said.
        assert!(local.ready(v3_1));
        assert_eq!(local.said(Some(0), v3_1), None);
        // Next version also wakes.
        assert!(local.ready(v4_0));
        assert_eq!(local.said(Some(0), v4_0), None);
        local.pressing = Some(0);
        assert!(!local.ready(v4_0));
    }

    #[test]
    fn resting_push_does_not_wake_and_active_push_at_same_version_wakes() {
        let mut l = list();
        let mut wakes = HashMap::new();
        let id = l.pins[2].id.clone();
        let mut rest = l.pins[2].clone();
        rest.resting = true;
        rest.waits_on_you = false;
        apply(
            &mut l,
            &mut wakes,
            PinsChange::Changed {
                pin: Box::new(rest.clone()),
            },
        );
        assert!(l.pins[2].resting);
        assert_eq!(wakes.get(&id).copied().unwrap_or(0), 0);

        // Resuming at the exact same version bumps wake.
        let mut active = rest.clone();
        active.resting = false;
        active.waits_on_you = true;
        apply(
            &mut l,
            &mut wakes,
            PinsChange::Changed {
                pin: Box::new(active),
            },
        );
        assert!(!l.pins[2].resting);
        assert_eq!(wakes.get(&id).copied(), Some(1));

        // Replacement snapshot wakes non-resting pins and prunes removed ones.
        let mut next = l.clone();
        next.pins[2].resting = false;
        let removed = next.pins.remove(1).id;
        wakes.insert(removed.clone(), 5);
        snapshot(Some(&l), &mut wakes, &next);
        assert_eq!(wakes.get(&id).copied(), Some(2));
        assert!(!wakes.contains_key(&removed));
    }
}
